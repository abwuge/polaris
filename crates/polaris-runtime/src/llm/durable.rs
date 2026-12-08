//! Durable provider boundary. Memory and chat composition happen before this
//! client; network retries happen after it. Only successful responses advance
//! the provider replay prefix, independently of sockets or executor lifetimes.
use super::{LlmClient, LlmError, LlmRequest, LlmResponse, ReplayHistory};
use crate::Store;
use polaris_core::{AgentId, TaskId};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::sync::Arc;

pub(crate) fn scoped(inner: Arc<dyn LlmClient>, store: Arc<Store>, task: TaskId, agent: AgentId) -> Arc<dyn LlmClient> {
    Arc::new(Client { inner, store, task, agent })
}

struct Client {
    inner: Arc<dyn LlmClient>,
    store: Arc<Store>,
    task: TaskId,
    agent: AgentId,
}

#[derive(Default, Serialize, Deserialize)]
struct Timeline {
    revision: u64,
    logical_hashes: Vec<String>,
    replay: Option<ReplayHistory>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    measured: Option<RequestUsage>,
}

/// The whole composed logical packet, after chat and memory wrappers.
/// Billed input implicitly includes provider-specific framing and replay.
#[derive(Serialize, Deserialize)]
struct RequestUsage {
    model: String,
    system_hash: String,
    binding: Option<u64>,
    bytes: u64,
    input: u32,
    output: u32,
}

impl RequestUsage {
    fn check(
        &self,
        remaining: u64,
        bytes: u64,
        appends_to_replay: bool,
        max_output: Option<u32>,
    ) -> Result<(), LlmError> {
        if self.bytes == 0 || self.input == 0 {
            return Ok(());
        }
        let scaled = |bytes: u64| {
            let tokens =
                (u128::from(bytes) * u128::from(self.input)).div_ceil(u128::from(self.bytes));
            u64::try_from(tokens).unwrap_or(u64::MAX)
        };
        let input = if appends_to_replay {
            // The previous completion becomes part of the next provider input.
            (u64::from(self.input) + u64::from(self.output))
                .saturating_add(scaled(bytes.saturating_sub(self.bytes)))
        } else {
            scaled(bytes)
        };
        let output = max_output.map_or(self.output, |limit| self.output.min(limit));
        if input.saturating_add(u64::from(output)) > remaining {
            return Err(LlmError::TaskBudget {
                remaining,
                input: Some(input),
                output,
                embedding_tokens: 0,
            });
        }
        Ok(())
    }
}

fn hash(items: &[Value]) -> String {
    crate::util::hash(&serde_json::to_string(items).expect("serialize context items"))
}

fn delta(previous: &[Value], current: &[Value]) -> (usize, Value) {
    let common = previous.iter().zip(current).take_while(|(a,b)| a == b).count();
    (common, json!({"prefix_items": common, "items": &current[common..]}))
}

fn storage(error: crate::store::StoreError) -> LlmError {
    LlmError::Provider(format!("持久化模型上下文失败：{error}"))
}

#[async_trait::async_trait]
impl LlmClient for Client {
    async fn complete(&self, mut request: LlmRequest) -> Result<LlmResponse, LlmError> {
        let Some(key) = &request.prompt_cache_key else {
            return self.inner.complete(request).await;
        };
        let stream = format!("model:{key}");
        let mut state: Timeline = self.store.context_state(self.task, self.agent, &stream)
            .await.map_err(storage)?.unwrap_or_default();
        let logical = request.response_input();
        let serialized = serde_json::to_string(&logical).expect("serialize context items");
        let bytes = serialized.len() as u64;
        let system_hash = crate::util::hash(request.system.as_deref().unwrap_or_default());
        let binding = self.inner.execution_identity();
        let model = request.model.0.clone();
        if let Some(remaining) = crate::acquisition::FRAME
            .try_with(|frame| frame.task_tokens_left)
            .ok()
            .flatten()
        {
            if remaining == 0 {
                return Err(LlmError::TaskBudget { remaining, input: None, output: 0, embedding_tokens: 0 });
            }
            if let Some(measured) = state.measured.as_ref().filter(|prior| {
                prior.model == model && prior.system_hash == system_hash && prior.binding == binding
            }) {
                let appends = state.replay.as_ref().is_some_and(|previous| {
                    logical.len() > previous.logical_input.len()
                        && logical.starts_with(&previous.logical_input)
                });
                measured.check(remaining, bytes, appends, request.max_tokens)?;
            }
        }
        // The journal holds the actual logical input deltas; the replay
        // holds the provider's committed prefix. Only hashes are needed here
        // to find the next logical delta, not a third copy of the transcript.
        let hashes: Vec<_> = logical.iter().map(|item| hash(std::slice::from_ref(item))).collect();
        let common = state.logical_hashes.iter().zip(&hashes).take_while(|(a,b)| a == b).count();
        let previous_len = state.logical_hashes.len();
        if common != previous_len {
            state.revision += 1;
        }
        let change = json!({"prefix_items": common, "items": &logical[common..]});
        state.logical_hashes = hashes;
        let logical_hash = crate::util::hash(&serialized);
        self.store.context_transition(self.task, self.agent, &stream, "request",
            &json!({"revision":state.revision,"input":change,"hash":logical_hash,
                "model":request.model,"reasoning_effort":request.reasoning_effort,
                "temperature":request.temperature,"max_tokens":request.max_tokens}), &state)
            .await.map_err(storage)?;
        tracing::info!(task_id=%self.task, agent_id=%self.agent, stream, revision=state.revision,
            prefix_items=common, previous_items=previous_len, input_items=state.logical_hashes.len(),
            input_hash=%logical_hash, "durable model request");
        request.replay = state.replay.clone();
        let result = self.inner.complete(request).await;
        match result {
            Ok(response) => {
                if response.replay.as_ref().is_some_and(|history| history.sent_len > history.input.len()) {
                    return Err(LlmError::Parse("invalid provider replay length".into()));
                }
                let actual = response.replay.as_ref().map(|history| {
                    let previous = state.replay.as_ref().map_or(&[][..], |history| history.input.as_slice());
                    let sent = &history.input[..history.sent_len];
                    let (common, change) = delta(previous, sent);
                    let digest = hash(sent);
                    tracing::info!(task_id=%self.task, agent_id=%self.agent, stream,
                        prefix_items=common, previous_items=previous.len(), input_items=sent.len(),
                        input_hash=%digest, "provider replay input");
                    json!({"input":change,"hash":digest,"parameters":history.parameters,
                        "output":&history.input[history.sent_len..]})
                });
                state.measured = Some(RequestUsage {
                    model, system_hash, binding, bytes,
                    input: response.usage.input_tokens, output: response.usage.output_tokens,
                });
                state.replay = response.replay.clone();
                self.store.context_transition(self.task, self.agent, &stream, "response",
                    &json!({"text":response.text,"provider":actual,"usage":response.usage}), &state)
                    .await.map_err(storage)?;
                Ok(response)
            }
            Err(error) => {
                // The last successful prefix remains available after any
                // transport failure, including a cancelled in-flight retry.
                Err(error)
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::llm::{Message, Role, TokenUsage, TransientKind};
    use polaris_core::{Goal, GoalId, TaskState, TaskStatus};

    struct Provider {
        expected: Option<ReplayHistory>,
        fail: bool,
    }

    #[async_trait::async_trait]
    impl LlmClient for Provider {
        async fn complete(&self, request: LlmRequest) -> Result<LlmResponse, LlmError> {
            assert_eq!(request.replay, self.expected);
            if self.fail {
                return Err(LlmError::transient(TransientKind::Connection));
            }
            let logical = request.response_input();
            let mut input = if let Some(previous) = &request.replay {
                let mut input = previous.input.clone();
                input.extend_from_slice(logical.strip_prefix(previous.logical_input.as_slice()).unwrap());
                input
            } else {
                logical.clone()
            };
            let sent_len = input.len();
            input.push(json!({"type":"reasoning","encrypted_content":"opaque-test"}));
            input.push(json!({"role":"assistant","content":"completed output"}));
            Ok(LlmResponse {
                text: "completed output".into(), usage: TokenUsage::default(),
                replay: Some(ReplayHistory {
                    scope: "fixture".into(), parameters: json!({"model":"test"}),
                    logical_input: logical, input, sent_len,
                }),
            })
        }
    }

    #[test]
    fn measured_budget_accounts_for_native_replay_and_explicit_output_ceiling() {
        let sample = RequestUsage {
            model: "sample".into(),
            system_hash: String::new(),
            binding: None,
            bytes: 10_000,
            input: 2_000,
            output: 100,
        };
        assert!(sample.check(2_100, 10_000, false, None).is_ok());
        assert!(matches!(
            sample.check(2_200, 10_001, true, None),
            Err(LlmError::TaskBudget {
                input: Some(2_101),
                output: 100,
                ..
            })
        ));
        assert!(sample.check(2_130, 10_001, true, Some(29)).is_ok());
        assert!(sample.check(1_100, 5_000, false, None).is_ok());
    }

    #[tokio::test]
    async fn failed_request_and_reopened_database_preserve_successful_provider_history() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("context.db");
        let task = TaskId::new();
        let agent = AgentId::new();
        let mut request = LlmRequest {
            replay: None, context_items: vec![], prompt_cache_key: Some("stable".into()),
            reasoning_effort: None, model: "test".into(), system: Some("original system".into()),
            messages: vec![Message { role: Role::User, content: "original goal".into(), images: vec![] }],
            temperature: None, max_tokens: None,
        };
        let store = Arc::new(Store::open(&path).await.unwrap());
        let goal = Goal { id: GoalId::new(), text: "task".into() };
        store.put_goal(&goal).await.unwrap();
        store.put_task(&TaskState { id: task, goal_id: goal.id, status: TaskStatus::Running }, "/tmp").await.unwrap();
        let first = scoped(Arc::new(Provider { expected: None, fail: false }), store.clone(), task, agent);
        let committed = first.complete(request.clone()).await.unwrap().replay.unwrap();
        drop(first);
        drop(store);
        request.messages.push(Message { role: Role::User, content: "next step".into(), images: vec![] });
        let store = Arc::new(Store::open(&path).await.unwrap());
        let failed = scoped(Arc::new(Provider { expected: Some(committed.clone()), fail: true }), store.clone(), task, agent);
        assert!(failed.complete(request.clone()).await.is_err());
        drop(failed);
        drop(store);
        let store = Arc::new(Store::open(&path).await.unwrap());
        let resumed = scoped(Arc::new(Provider { expected: Some(committed.clone()), fail: false }), store.clone(), task, agent);
        let result = resumed.complete(request).await.unwrap().replay.unwrap();
        assert!(result.input.starts_with(&committed.input));
        assert_eq!(result.input[committed.input.len()]["content"], "next step");
        let events: Vec<String> = sqlx::query_scalar(
            "SELECT kind FROM context_events WHERE task_id=? AND agent_id=? ORDER BY seq"
        ).bind(task.to_string()).bind(agent.to_string()).fetch_all(&store.pool).await.unwrap();
        assert_eq!(events, ["request", "response", "request", "request", "response"]);
    }
}
