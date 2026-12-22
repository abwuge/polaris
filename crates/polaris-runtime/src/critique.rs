//! Lightweight, out-of-band, clean-context first-principles critique primitive.
//!
//! Strictly advisory: no conversation history, no tool definitions, no AgentNode,
//! no RoleTree mutation, no veto/reject/block power, strict fail-open, and
//! immediate preemption when a new user message arrives.

use std::{
    future::Future,
    time::{Duration, Instant},
};

use serde::{Deserialize, Serialize};

use crate::llm::{LlmClient, LlmRequest, Message, ModelId, Role};

pub const CRITIQUE_PROMPT: &str = include_str!("../../../prompts/critique.md");
pub const MAX_PROBLEM_BYTES: usize = 1024;
pub const MAX_PROPOSED_CHANGE_BYTES: usize = 4096;
pub const MAX_ALTERNATIVES: usize = 4;
pub const MAX_CONSTRAINTS: usize = 6;
pub const DEFAULT_CRITIQUE_TIMEOUT: Duration = Duration::from_secs(15);

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CritiqueRequest {
    pub problem: String,
    pub proposed_change: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub alternatives: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub constraints: Vec<String>,
}

impl CritiqueRequest {
    pub fn validate(&self) -> Result<(), String> {
        let problem = self.problem.trim();
        if problem.is_empty() {
            return Err("critique problem must not be empty".into());
        }
        if self.problem.len() > MAX_PROBLEM_BYTES {
            return Err(format!(
                "critique problem exceeds {MAX_PROBLEM_BYTES} UTF-8 bytes ({} bytes)",
                self.problem.len()
            ));
        }
        let proposed = self.proposed_change.trim();
        if proposed.is_empty() {
            return Err("critique proposed_change must not be empty".into());
        }
        if self.proposed_change.len() > MAX_PROPOSED_CHANGE_BYTES {
            return Err(format!(
                "critique proposed_change exceeds {MAX_PROPOSED_CHANGE_BYTES} UTF-8 bytes ({} bytes)",
                self.proposed_change.len()
            ));
        }
        if self.alternatives.len() > MAX_ALTERNATIVES {
            return Err(format!(
                "critique alternatives exceeds max {MAX_ALTERNATIVES} items ({})",
                self.alternatives.len()
            ));
        }
        if self.constraints.len() > MAX_CONSTRAINTS {
            return Err(format!(
                "critique constraints exceeds max {MAX_CONSTRAINTS} items ({})",
                self.constraints.len()
            ));
        }
        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CritiqueAdvice {
    #[serde(default)]
    pub hardcoded_risks: Vec<String>,
    #[serde(default)]
    pub patch_on_wrong_base: Vec<String>,
    #[serde(default)]
    pub subtraction_options: Vec<String>,
    #[serde(default)]
    pub key_questions: Vec<String>,
}

/// Purely advisory receipt. Intentionally has no pass/reject/block fields.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "status", rename_all = "snake_case")]
pub enum CritiqueReceipt {
    Advisory {
        advice: CritiqueAdvice,
        latency_ms: u64,
    },
    Skipped {
        reason: String,
    },
}

impl CritiqueReceipt {
    pub fn skipped(reason: impl Into<String>) -> Self {
        Self::Skipped {
            reason: reason.into(),
        }
    }

    pub fn to_observation_json(&self) -> String {
        serde_json::to_string(self)
            .unwrap_or_else(|_| r#"{"status":"skipped","reason":"serialize_failed"}"#.into())
    }
}

/// Build the clean-context single-turn request with zero history and zero tools.
pub(crate) fn build_clean_context_request(
    model: &ModelId,
    request: &CritiqueRequest,
) -> Result<LlmRequest, String> {
    let payload = serde_json::to_string(request).map_err(|e| format!("encode_failed: {e}"))?;
    Ok(LlmRequest {
        tools: Vec::new(),
        replay: None,
        context_items: Vec::new(),
        prompt_cache_key: None,
        model: model.clone(),
        system: Some(CRITIQUE_PROMPT.to_owned()),
        messages: vec![Message {
            role: Role::User,
            content: payload,
            images: Vec::new(),
        }],
        temperature: None,
        max_tokens: Some(1024),
    })
}

/// Parse strict JSON advice (tolerating an optional ```json code fence).
pub(crate) fn parse_advice(raw: &str) -> Result<CritiqueAdvice, String> {
    let trimmed = raw.trim();
    let candidate = strip_json_fence(trimmed);
    let value: serde_json::Value =
        serde_json::from_str(candidate).map_err(|e| format!("invalid_json: {e}"))?;
    let Some(obj) = value.as_object() else {
        return Err("expected_json_object".into());
    };
    for required_key in [
        "hardcoded_risks",
        "patch_on_wrong_base",
        "subtraction_options",
        "key_questions",
    ] {
        let Some(arr) = obj.get(required_key).and_then(|v| v.as_array()) else {
            return Err(format!("missing_or_invalid_field:{required_key}"));
        };
        if !arr.iter().all(|item| item.is_string()) {
            return Err(format!("non_string_entry:{required_key}"));
        }
    }
    let mut advice: CritiqueAdvice =
        serde_json::from_value(value).map_err(|e| format!("decode_failed: {e}"))?;
    advice.hardcoded_risks.retain(|s| !s.trim().is_empty());
    advice.patch_on_wrong_base.retain(|s| !s.trim().is_empty());
    advice.subtraction_options.retain(|s| !s.trim().is_empty());
    advice.key_questions.retain(|s| !s.trim().is_empty());
    advice.key_questions.truncate(3);
    Ok(advice)
}

fn strip_json_fence(input: &str) -> &str {
    if let Some(rest) = input.strip_prefix("```") {
        let after_lang = rest
            .find('\n')
            .map(|idx| &rest[idx + 1..])
            .unwrap_or(rest);
        if let Some(body) = after_lang.strip_suffix("```") {
            return body.trim();
        }
    }
    input
}

/// Run a clean-context critique without preemption.
pub async fn run_critique(
    client: Option<&dyn LlmClient>,
    model: &ModelId,
    request: &CritiqueRequest,
    timeout: Duration,
) -> CritiqueReceipt {
    run_critique_with_preempt(client, model, request, timeout, std::future::pending()).await
}

/// Run a clean-context critique that aborts immediately if `preempt` resolves
/// (for instance, when a new user message arrives on `chat_ready`).
pub async fn run_critique_with_preempt<P>(
    client: Option<&dyn LlmClient>,
    model: &ModelId,
    request: &CritiqueRequest,
    timeout: Duration,
    preempt: P,
) -> CritiqueReceipt
where
    P: Future<Output = ()> + Send,
{
    let Some(client) = client else {
        return CritiqueReceipt::skipped("stateless_client_unavailable");
    };
    if client.agent().is_some() {
        return CritiqueReceipt::skipped("stateless_client_unavailable");
    }
    if let Err(reason) = request.validate() {
        return CritiqueReceipt::skipped(reason);
    }
    let llm_request = match build_clean_context_request(model, request) {
        Ok(req) => req,
        Err(reason) => return CritiqueReceipt::skipped(reason),
    };

    let started = Instant::now();
    let completion = client.complete(llm_request);
    tokio::pin!(preempt);
    tokio::pin!(completion);

    let outcome = tokio::select! {
        biased;
        _ = &mut preempt => {
            return CritiqueReceipt::skipped("preempted_by_user_message");
        }
        result = tokio::time::timeout(timeout, &mut completion) => result,
    };

    let latency_ms = started.elapsed().as_millis().min(u64::MAX as u128) as u64;
    match outcome {
        Err(_) => CritiqueReceipt::skipped("timeout"),
        Ok(Err(_)) => CritiqueReceipt::skipped("llm_error"),
        Ok(Ok(response)) => match parse_advice(&response.text) {
            Ok(advice) => CritiqueReceipt::Advisory { advice, latency_ms },
            Err(_) => CritiqueReceipt::skipped("parse_failed"),
        },
    }
}

#[cfg(test)]
mod tests {
    use std::sync::{Arc, Mutex};

    use async_trait::async_trait;
    use tokio::sync::Notify;

    use super::*;
    use crate::llm::{LlmError, LlmResponse, TokenUsage};

    struct MockCritiqueClient {
        captured: Arc<Mutex<Vec<LlmRequest>>>,
        behavior: MockBehavior,
    }

    enum MockBehavior {
        Reply(String),
        Fail,
        Hang { started: Arc<Notify> },
    }

    #[async_trait]
    impl LlmClient for MockCritiqueClient {
        async fn complete(&self, request: LlmRequest) -> Result<LlmResponse, LlmError> {
            self.captured.lock().unwrap().push(request);
            match &self.behavior {
                MockBehavior::Reply(text) => Ok(LlmResponse {
                    tool_calls: Vec::new(),
                    replay: None,
                    text: text.clone(),
                    usage: TokenUsage::default(),
                }),
                MockBehavior::Fail => Err(LlmError::Provider("upstream unavailable".into())),
                MockBehavior::Hang { started } => {
                    started.notify_one();
                    std::future::pending::<Result<LlmResponse, LlmError>>().await
                }
            }
        }
    }

    fn sample_request() -> CritiqueRequest {
        CritiqueRequest {
            problem: "是否需要为重试队列增加一层新的硬编码白名单".into(),
            proposed_change: "移除旧白名单，直接复用统一的无状态重试策略".into(),
            alternatives: vec!["保留只读兼容".into()],
            constraints: vec!["不阻塞用户消息".into()],
        }
    }

    #[tokio::test]
    async fn clean_context_omits_history_and_tools() {
        let captured = Arc::new(Mutex::new(Vec::new()));
        let client = MockCritiqueClient {
            captured: captured.clone(),
            behavior: MockBehavior::Reply(
                serde_json::json!({
                    "hardcoded_risks": ["避免按命令名写死白名单"],
                    "patch_on_wrong_base": [],
                    "subtraction_options": ["直接删除旧门禁层"],
                    "key_questions": ["是否真的需要额外状态机？"]
                })
                .to_string(),
            ),
        };
        let model = ModelId::new("test-model");
        let receipt = run_critique(
            Some(&client),
            &model,
            &sample_request(),
            DEFAULT_CRITIQUE_TIMEOUT,
        )
        .await;

        assert!(matches!(receipt, CritiqueReceipt::Advisory { .. }));
        let calls = captured.lock().unwrap();
        assert_eq!(calls.len(), 1);
        let req = &calls[0];
        assert!(req.tools.is_empty(), "critique must omit tool definitions");
        assert!(req.replay.is_none(), "critique must omit previous_response_id/replay");
        assert!(req.context_items.is_empty(), "critique must omit conversation history");
        assert!(req.prompt_cache_key.is_none());
        assert_eq!(req.system.as_deref(), Some(CRITIQUE_PROMPT));
        assert_eq!(req.messages.len(), 1);
        assert_eq!(req.messages[0].role, Role::User);
    }

    #[tokio::test]
    async fn advisory_never_injects_intervention_or_blocks() {
        let captured = Arc::new(Mutex::new(Vec::new()));
        let client = MockCritiqueClient {
            captured,
            behavior: MockBehavior::Reply(
                serde_json::json!({
                    "hardcoded_risks": ["hardcoded threshold"],
                    "patch_on_wrong_base": ["patches symptom"],
                    "subtraction_options": ["delete redundant cache"],
                    "key_questions": ["Q1", "Q2", "Q3", "Q4_trimmed"]
                })
                .to_string(),
            ),
        };
        let receipt = run_critique(
            Some(&client),
            &ModelId::new("test-model"),
            &sample_request(),
            DEFAULT_CRITIQUE_TIMEOUT,
        )
        .await;

        let serialized = serde_json::to_value(&receipt).unwrap();
        assert_eq!(serialized["status"], "advisory");
        assert!(serialized.get("passed").is_none());
        assert!(serialized.get("reject").is_none());
        assert!(serialized.get("block").is_none());
        assert!(serialized.get("intervention").is_none());
        match receipt {
            CritiqueReceipt::Advisory { advice, .. } => {
                assert_eq!(advice.hardcoded_risks, vec!["hardcoded threshold"]);
                assert_eq!(advice.patch_on_wrong_base, vec!["patches symptom"]);
                assert_eq!(advice.subtraction_options, vec!["delete redundant cache"]);
                assert_eq!(advice.key_questions, vec!["Q1", "Q2", "Q3"]);
            }
            other => panic!("expected Advisory, got {other:?}"),
        }
    }

    #[tokio::test]
    async fn timeout_error_and_parse_failure_fail_open() {
        let model = ModelId::new("test-model");
        let req = sample_request();

        // 1. Timeout fails open without retry
        let started = Arc::new(Notify::new());
        let timeout_calls = Arc::new(Mutex::new(Vec::new()));
        let slow_client = MockCritiqueClient {
            captured: timeout_calls.clone(),
            behavior: MockBehavior::Hang { started },
        };
        let timeout_receipt =
            run_critique(Some(&slow_client), &model, &req, Duration::from_millis(25)).await;
        assert_eq!(timeout_receipt, CritiqueReceipt::skipped("timeout"));
        assert_eq!(timeout_calls.lock().unwrap().len(), 1);

        // 2. Network/provider error fails open without retry
        let error_calls = Arc::new(Mutex::new(Vec::new()));
        let err_client = MockCritiqueClient {
            captured: error_calls.clone(),
            behavior: MockBehavior::Fail,
        };
        let err_receipt =
            run_critique(Some(&err_client), &model, &req, DEFAULT_CRITIQUE_TIMEOUT).await;
        assert_eq!(err_receipt, CritiqueReceipt::skipped("llm_error"));
        assert_eq!(error_calls.lock().unwrap().len(), 1);

        // 3. Parse failure fails open without retry
        let bad_json_client = MockCritiqueClient {
            captured: Arc::new(Mutex::new(Vec::new())),
            behavior: MockBehavior::Reply("not valid json".into()),
        };
        let parse_receipt =
            run_critique(Some(&bad_json_client), &model, &req, DEFAULT_CRITIQUE_TIMEOUT).await;
        assert_eq!(parse_receipt, CritiqueReceipt::skipped("parse_failed"));

        // 4. Missing stateless client fails open
        let missing_receipt =
            run_critique(None, &model, &req, DEFAULT_CRITIQUE_TIMEOUT).await;
        assert_eq!(
            missing_receipt,
            CritiqueReceipt::skipped("stateless_client_unavailable")
        );
    }

    #[tokio::test]
    async fn user_message_preempts_inflight_critique() {
        let started = Arc::new(Notify::new());
        let user_arrived = Arc::new(Notify::new());
        let client = MockCritiqueClient {
            captured: Arc::new(Mutex::new(Vec::new())),
            behavior: MockBehavior::Hang {
                started: started.clone(),
            },
        };

        let trigger_started = started.clone();
        let trigger_user = user_arrived.clone();
        tokio::spawn(async move {
            trigger_started.notified().await;
            trigger_user.notify_one();
        });

        let began = Instant::now();
        let receipt = run_critique_with_preempt(
            Some(&client),
            &ModelId::new("test-model"),
            &sample_request(),
            Duration::from_secs(15),
            user_arrived.notified(),
        )
        .await;

        assert_eq!(
            receipt,
            CritiqueReceipt::skipped("preempted_by_user_message")
        );
        assert!(
            began.elapsed() < Duration::from_secs(1),
            "preemption must return immediately without waiting for timeout"
        );
    }
}
