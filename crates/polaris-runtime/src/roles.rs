//! Isolated review, decision, and correction roles.

use std::sync::Arc;

use polaris_core::{
    Decision, DecisionId, DeviationLevel, Event, EventSeq, Goal, InterventionLevel,
};
use serde::{de::DeserializeOwned, Deserialize, Serialize};

use crate::llm::{LlmClient, LlmRequest, Message, ModelId, Role, TokenUsage};
use crate::qa::QaOutcome;

#[derive(Debug, thiserror::Error)]
#[error("{message}")]
pub struct RoleError {
    pub message: String,
    pub usage: TokenUsage,
}

impl RoleError {
    pub fn new(message: impl Into<String>) -> Self {
        Self {
            message: message.into(),
            usage: TokenUsage::default(),
        }
    }
}

pub type RoleResult<T> = Result<(T, TokenUsage), RoleError>;

pub(crate) async fn ask<T: DeserializeOwned>(
    client: &dyn LlmClient,
    model: &ModelId,
    system: &str,
    payload: serde_json::Value,
) -> RoleResult<T> {
    let response = client
        .complete(LlmRequest {
            context_items: vec![],
            model: model.clone(),
            system: Some(system.to_owned()),
            messages: vec![Message {
                role: Role::User,
                content: payload.to_string(),
            }],
            temperature: None,
            max_tokens: Some(4096),
        })
        .await
        .map_err(|e| RoleError::new(e.to_string()))?;
    // Some compatible gateways wrap JSON in a Markdown code block.
    let raw = response.text.trim();
    let raw = raw
        .strip_prefix("```json")
        .or_else(|| raw.strip_prefix("```"))
        .and_then(|s| s.strip_suffix("```"))
        .unwrap_or(raw)
        .trim();
    let parsed = serde_json::from_str(raw).map_err(|e| RoleError {
        message: format!("invalid role response: {e}"),
        usage: response.usage,
    })?;
    Ok((parsed, response.usage))
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DeviationReport {
    pub deviation: DeviationLevel,
    pub confidence: f32,
    pub rationale: String,
    pub evidence: Vec<String>,
}

pub struct DeviationAnalyzer {
    client: Arc<dyn LlmClient>,
    model: ModelId,
}

impl DeviationAnalyzer {
    pub fn new(client: Arc<dyn LlmClient>, model: ModelId) -> Self {
        Self { client, model }
    }

    pub async fn analyze(
        &self,
        goal: &Goal,
        events: &[Event],
        workspace_evidence: &str,
    ) -> RoleResult<DeviationReport> {
        let (report, usage): (DeviationReport, _) = ask(self.client.as_ref(), &self.model,
            include_str!("../../../prompts/quality-review.md"),
            serde_json::json!({ "goal": goal, "events": events, "workspace_evidence": workspace_evidence }),
        ).await?;
        validate_confidence(report.confidence, usage)?;
        Ok((report, usage))
    }
}

pub struct Assistant {
    client: Arc<dyn LlmClient>,
    model: ModelId,
}

#[derive(Deserialize)]
struct Judgement {
    level: InterventionLevel,
    rationale: String,
    confidence: f32,
}

impl Assistant {
    pub fn new(client: Arc<dyn LlmClient>, model: ModelId) -> Self {
        Self { client, model }
    }

    pub async fn decide(
        &self,
        node: &polaris_core::AgentNode,
        goal: &Goal,
        applies_at: EventSeq,
        report: &DeviationReport,
        last_decision: Option<&Decision>,
        completion: Option<&QaOutcome>,
    ) -> RoleResult<Decision> {
        let (mut judgement, usage): (Judgement, _) = ask(
            self.client.as_ref(),
            &self.model,
            include_str!("../../../prompts/assistant.md"),
            serde_json::json!({ "goal": goal, "review": report, "previous_decision": last_decision,
                "completion": completion }),
        )
        .await?;
        validate_confidence(judgement.confidence, usage)?;
        // A model decision cannot waive a failed acceptance check.
        if completion.is_some_and(|qa| !qa.passed)
            && matches!(
                judgement.level,
                InterventionLevel::Allow | InterventionLevel::Remind
            )
        {
            judgement.level = InterventionLevel::Correct;
            judgement.rationale = format!("验收未通过，需要补做。{}", judgement.rationale);
        }
        // Weak semantic evidence can justify a reminder, not a forced correction.
        if completion.is_none()
            && report.confidence < 0.7
            && matches!(
                judgement.level,
                InterventionLevel::Correct | InterventionLevel::Terminate
            )
        {
            judgement.level = InterventionLevel::Remind;
        }
        Ok((
            Decision {
                id: DecisionId::new(),
                task_id: node.task_id,
                agent_id: node.id,
                applies_at,
                deviation: report.deviation,
                level: judgement.level,
                rationale: judgement.rationale,
                instruction: None,
                confidence: judgement.confidence,
            },
            usage,
        ))
    }
}

pub struct TechDirector {
    client: Arc<dyn LlmClient>,
    model: ModelId,
}

#[derive(Deserialize)]
struct Correction {
    instruction: String,
}

impl TechDirector {
    pub fn new(client: Arc<dyn LlmClient>, model: ModelId) -> Self {
        Self { client, model }
    }

    pub async fn direct(
        &self,
        goal: &Goal,
        decision: &Decision,
        report: &DeviationReport,
        workspace_evidence: &str,
        completion: Option<&QaOutcome>,
    ) -> RoleResult<String> {
        let (correction, usage): (Correction, _) = ask(
            self.client.as_ref(),
            &self.model,
            include_str!("../../../prompts/tech-director.md"),
            serde_json::json!({ "goal": goal, "decision": decision, "review": report,
                "workspace_evidence": workspace_evidence, "completion": completion }),
        )
        .await?;
        if correction.instruction.trim().is_empty() {
            return Err(RoleError {
                message: "technical instruction was empty".into(),
                usage,
            });
        }
        Ok((correction.instruction, usage))
    }
}

fn validate_confidence(confidence: f32, usage: TokenUsage) -> Result<(), RoleError> {
    if !confidence.is_finite() || !(0.0..=1.0).contains(&confidence) {
        return Err(RoleError {
            message: "confidence must be between 0 and 1".into(),
            usage,
        });
    }
    Ok(())
}
