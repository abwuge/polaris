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
        let logical_hash = hash(&logical);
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
