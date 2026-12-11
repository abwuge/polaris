//! Durable provider boundary. Memory and chat composition happen before this
//! client; each runtime network retry re-enters it. Only successful responses advance
//! the provider replay prefix, independently of sockets or executor lifetimes.
use super::{LlmClient, LlmError, LlmRequest, LlmResponse, ReplayHistory, TokenUsage};
use crate::Store;
use polaris_core::{AgentId, TaskId};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::sync::{Arc, Mutex, atomic::{AtomicBool, Ordering}};

#[cfg(test)]
pub(crate) fn scoped(inner: Arc<dyn LlmClient>, store: Arc<Store>, task: TaskId, agent: AgentId) -> Arc<dyn LlmClient> {
    scoped_with_budget(inner, store, task, agent, None, None)
}

pub(crate) fn scoped_with_budget(
    inner: Arc<dyn LlmClient>, store: Arc<Store>, task: TaskId, agent: AgentId,
    allowance: Option<Arc<super::allowance::TaskAllowance>>, output_ceiling: Option<u32>,
) -> Arc<dyn LlmClient> {
    Arc::new(Client { inner, store, task, agent, allowance, output_ceiling })
}

/// One remote compaction opportunity per executor decision. It is evaluated
/// only at the provider boundary, after the complete logical request has been
/// composed and its prefix checked against the last committed provider input.
pub(crate) struct RemoteCompaction {
    limits: Option<polaris_core::ModelLimits>,
    trigger_bytes: Option<u64>,
    pub force: AtomicBool,
    pub usage: Mutex<Option<TokenUsage>>,
}

impl RemoteCompaction {
    pub(crate) fn new(limits: Option<polaris_core::ModelLimits>, trigger_bytes: Option<u64>) -> Self {
        Self { limits, trigger_bytes, force: AtomicBool::new(false), usage: Mutex::new(None) }
    }

    fn due(&self, previous: &ReplayHistory, measured: &RequestUsage) -> bool {
        self.force.load(Ordering::Relaxed)
            || self.trigger_bytes.is_some_and(|threshold|
                serde_json::to_vec(&previous.input).is_ok_and(|bytes| bytes.len() as u64 >= threshold))
            || self.limits.and_then(|limits| limits.input.into_iter().chain(limits.context).min())
                .is_some_and(|limit| (u64::from(measured.input) + u64::from(measured.output)) * 10 >= u64::from(limit) * 9)
    }
}

tokio::task_local! {
    pub(crate) static REMOTE_COMPACTION: Arc<RemoteCompaction>;
}

/// Chat and review use the same native window policy as execution. A retry
/// never edits the logical history; only the provider can compact its prefix.
pub(crate) async fn complete_window(
    client: &dyn LlmClient, request: LlmRequest, settings: &polaris_core::ContextSettings,
    limits: Option<polaris_core::ModelLimits>,
) -> (Result<LlmResponse, LlmError>, TokenUsage) {
    if !settings.enabled || !client.uses_remote_compaction(&request.model) {
        return (client.complete(request).await, TokenUsage::default());
    }
    let ticket = Arc::new(RemoteCompaction::new(limits, settings.trigger_bytes));
    let mut result = REMOTE_COMPACTION.scope(ticket.clone(), client.complete(request.clone())).await;
    if matches!(result, Err(LlmError::ContextLength)) && ticket.usage.lock().unwrap().is_none() {
        ticket.force.store(true, Ordering::Relaxed);
        result = REMOTE_COMPACTION.scope(ticket.clone(), client.complete(request)).await;
    }
    let usage = ticket.usage.lock().unwrap().unwrap_or_default();
    (result, usage)
}

struct Client {
    allowance: Option<Arc<super::allowance::TaskAllowance>>,
    output_ceiling: Option<u32>,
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
    #[cfg(test)]
    fn estimate(&self, bytes: u64, appends_to_replay: bool) -> u64 {
        let scaled = |bytes: u64| {
            let tokens =
                (u128::from(bytes) * u128::from(self.input)).div_ceil(u128::from(self.bytes));
            u64::try_from(tokens).unwrap_or(u64::MAX)
        };
        if appends_to_replay {
            // The previous completion becomes part of the next provider input.
            (u64::from(self.input) + u64::from(self.output))
                .saturating_add(scaled(bytes.saturating_sub(self.bytes)))
        } else {
            scaled(bytes)
        }
    }

    #[cfg(test)]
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
        let input = self.estimate(bytes, appends_to_replay);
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

impl Client {
    async fn compact_committed(
        &self, stream: &str, request: &LlmRequest, logical: &[Value],
        state: &mut Timeline, ticket: &RemoteCompaction,
    ) -> Result<(), LlmError> {
        if ticket.usage.lock().unwrap().is_some() { return Ok(()); }
        let force = ticket.force.load(Ordering::Relaxed);
        let compatible = state.replay.as_ref().zip(state.measured.as_ref()).filter(|(previous, measured)| {
            previous.sent_len <= previous.input.len()
                && !previous.input.is_empty()
                && previous.parameters["model"].as_str() == Some(request.model.0.as_str())
                && previous.parameters["prompt_cache_key"].as_str() == request.prompt_cache_key.as_deref()
                && measured.model == request.model.0
                && logical.starts_with(&previous.logical_input)
        });
        let Some((previous, measured)) = compatible else {
            // A changed authorized prefix (e.g. revoked memory) cannot be
            // compacted from stale history. An already compacted window must
            // not be compressed again before any subsequent successful call.
            return if force { Err(LlmError::ContextLength) } else { Ok(()) };
        };
        if !ticket.due(previous, measured) { return Ok(()); }
        let remaining = crate::acquisition::FRAME.try_with(|frame| frame.task_tokens_left).ok().flatten();
        if self.allowance.is_some() || remaining.is_some() {
            return Err(LlmError::Provider("当前任务设定了严格 token 额度，而远程压缩不支持事前限制输出 token；原上下文已保留。".into()));
        }

        // Use the original native replay, including every original message,
        // assistant output and encrypted reasoning. Never re-encode tool
        // results, re-insert the system prompt or rebuild a transcript.
        let response = self.inner.compact(LlmRequest {
            replay: Some(previous.clone()),
            context_items: Vec::new(),
            prompt_cache_key: request.prompt_cache_key.clone(),
            reasoning_effort: request.reasoning_effort,
            model: request.model.clone(),
            system: None,
            messages: Vec::new(),
            temperature: None,
            max_tokens: None,
        }).await?;
        *ticket.usage.lock().unwrap() = Some(response.usage);
        if !response.output.iter().any(|item| item["type"] == "compaction"
            && item["encrypted_content"].as_str().is_some_and(|content| !content.is_empty())) {
            return Err(LlmError::Parse("远程压缩缺少有效压缩项，原上下文已保留".into()));
        }
        let input_hash = hash(&previous.input);
        let input_items = previous.input.len();
        let mut compacted = previous.clone();
        compacted.sent_len = response.output.len();
        compacted.input = response.output;
        // Keep the logical transcript and its prefix mapping unchanged.
        // Only the provider's active window changes, atomically and durably.
        state.replay = Some(compacted);
        state.measured = None;
        let replay = state.replay.as_ref().unwrap();
        self.store.context_transition(self.task, self.agent, stream, "compaction",
            &json!({"input_hash":input_hash,"input_items":input_items,
                "output":replay.input,"usage":response.usage,
                "prompt_cache_key":request.prompt_cache_key}), state).await.map_err(storage)?;
        tracing::info!(task_id=%self.task, agent_id=%self.agent, stream,
            input_hash=%input_hash, input_items, output_items=replay.input.len(),
            input_tokens=response.usage.input_tokens, cached_input_tokens=?response.usage.cached_input_tokens,
            "compacted exact committed provider replay");
        Ok(())
    }

    async fn dispatch(&self, request:LlmRequest, mut reservation:Option<super::allowance::Reservation>) -> Result<LlmResponse,LlmError> {
        if let Some(grant)=&mut reservation { grant.mark_sending().await?; }
        let result=if reservation.is_some() {
            polaris_plugin_sdk::llm::SINGLE_ACCOUNTED_SEND.scope((),self.inner.complete(request)).await
        } else { self.inner.complete(request).await };
        if let Some(grant)=reservation { grant.finish(&result).await?; }
        result
    }
}

#[async_trait::async_trait]
impl LlmClient for Client {
    fn uses_remote_compaction(&self, model: &super::ModelId) -> bool {
        self.inner.uses_remote_compaction(model)
    }

    async fn complete(&self, mut request: LlmRequest) -> Result<LlmResponse, LlmError> {
        let stream = request.prompt_cache_key.as_ref().map(|key| format!("model:{key}"));
        let mut state: Timeline = if let Some(stream) = &stream {
            self.store.context_state(self.task, self.agent, stream).await.map_err(storage)?.unwrap_or_default()
        } else {
            Timeline::default()
        };
        let logical = request.response_input();
        let prior = state.replay.as_ref().or(request.replay.as_ref());
        let reset_reason = if let Some(prior) = prior {
            if prior.parameters["model"].as_str().is_some_and(|model| model != request.model.0) {
                Some("explicit model change")
            } else if !logical.starts_with(&prior.logical_input) {
                let reason = super::AUTHORIZED_REPLAY_RESET.try_with(|reason| *reason).ok();
                if reason.is_none() {
                    let common = prior.logical_input.iter().zip(&logical).take_while(|(a,b)| a == b).count();
                    tracing::error!(task_id=%self.task, agent_id=%self.agent, cache_key=?request.prompt_cache_key,
                        prefix_items=common, previous_items=prior.logical_input.len(), input_items=logical.len(),
                        "rejected unexplained provider prefix replacement");
                    return Err(LlmError::Provider("检测到未经授权的模型历史前缀改写；未发送请求，原始 replay 与缓存状态已保留。".into()));
                }
                reason
            } else { None }
        } else { None };
        if let Some(reason) = reset_reason {
            tracing::warn!(task_id=%self.task, agent_id=%self.agent, reason, "explicit provider prefix reset");
        }
        if let Some(stream) = &stream {
            if reset_reason.is_none() && self.inner.uses_remote_compaction(&request.model) {
                if let Ok(ticket) = REMOTE_COMPACTION.try_with(Clone::clone) {
                    self.compact_committed(stream, &request, &logical, &mut state, &ticket).await?;
                }
            }
        }
        let serialized = serde_json::to_string(&logical).expect("serialize context items");
        let bytes = serialized.len() as u64;
        let system_hash = crate::util::hash(request.system.as_deref().unwrap_or_default());
        let binding = self.inner.execution_identity();
        let model = request.model.0.clone();
        let remaining = crate::acquisition::FRAME.try_with(|frame| frame.task_tokens_left).ok().flatten();
        // No cache key and the first request for a new role/QA stream still spend
        // the same task allowance. A cold packet uses a conservative UTF-8 byte
        // proxy; changed content must never inherit a prior token-density estimate.
        let mut reservation = None;
        if self.allowance.is_some() || remaining.is_some() {
            if !self.inner.supports_single_dispatch() {
                return Err(LlmError::Provider("当前模型连接未声明可以逐次核算发送；请在有限任务额度下选择支持该能力的连接。本次请求尚未发送。".into()));
            }
            let measured = state.measured.as_ref().filter(|prior| prior.input > 0 && prior.bytes > 0
                && prior.model == model && prior.system_hash == system_hash && prior.binding == binding);
            let replay = state.replay.as_ref().or(request.replay.as_ref()).filter(|prev| reset_reason.is_none() && logical.starts_with(&prev.logical_input));
            // A response/input-token ratio is not an upper bound, including for a
            // fresh reviewer sharing the business model. Reuse an actual billed
            // count only for byte-identical per-item history on this stream/binding.
            // Changed packets use the full physical UTF-8 input as a conservative
            // text allowance. Input bytes are a proxy, never a billed token figure.
            let same_input = measured.is_some() && state.logical_hashes.len() == logical.len()
                && state.logical_hashes.iter().zip(&logical)
                    .all(|(prior, item)| prior == &hash(std::slice::from_ref(item)));
            let mut input = if let Some(sample) = measured.filter(|_| same_input) {
                u64::from(sample.input)
            } else if let Some(prev) = replay {
                let reused = if logical.len() == prev.logical_input.len() { prev.sent_len } else { prev.input.len() };
                let physical = prev.input.get(..reused).unwrap_or(&prev.input);
                let suffix = &logical[prev.logical_input.len()..];
                let body_bytes = serde_json::to_vec(physical).map_or(u64::MAX, |v| v.len() as u64)
                    .saturating_add(serde_json::to_vec(suffix).map_or(u64::MAX, |v| v.len() as u64));
                // For a true append, its already charged provider input/output is
                // known. All newly appended bytes are conservatively available
                // for tokenization; unrelated replacement packets never inherit it.
                if let Some(sample) = measured.filter(|_| !suffix.is_empty()) {
                    (u64::from(sample.input) + u64::from(sample.output))
                        .saturating_add(serde_json::to_vec(suffix).map_or(u64::MAX,|v|v.len() as u64))
                        .min(body_bytes)
                } else { body_bytes }
            } else { bytes };
            let ceiling = request.max_tokens.into_iter().chain(self.output_ceiling)
                .chain(self.inner.output_token_ceiling(&request.model)).min();
            let expected = measured.map_or(1, |sample| sample.output.max(1)).min(ceiling.unwrap_or(u32::MAX));
            let account = self.allowance.clone().unwrap_or_else(||super::allowance::TaskAllowance::new(remaining.unwrap()));
            let media = super::needs_media_count(&logical, replay);
            // While a delegation is outstanding, its caller and its children
            // can need the balance independently. A cancelled send retains its
            // full quote. Prefer the provider count over holding UTF-8 bytes.
            let shared = !same_input && account.has_delegated_work();
            if media || shared || input.saturating_add(u64::from(expected.max(1))) > account.available(remaining) {
                let mut count_request = request.clone();
                count_request.replay = if reset_reason.is_some() { None } else { state.replay.clone().or(count_request.replay) };
                let bound = self.inner.input_token_bound(&count_request).await;
                if media {
                    input = bound.ok_or_else(|| LlmError::Provider("任务含图像或其他媒体输入，当前连接无法事前核算其 token，模型请求尚未发送。".into()))?;
                } else if let Some(bound) = bound {
                    input = bound;
                }
            }
            let grant = account.reserve(remaining, input, expected, ceiling).await?;
            // Preserve provider defaults when its advertised maximum already fits.
            // A task-selected cap is transmitted only when it constrains the reply.
            if ceiling.is_none_or(|declared| grant.output_limit < declared) {
                request.max_tokens = Some(grant.output_limit);
            }
            reservation = Some(grant);
        }
        let Some(stream) = stream else {
            if reset_reason.is_some() { request.replay = None; }
            return self.dispatch(request,reservation).await;
        };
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
                "temperature":request.temperature,"max_tokens":request.max_tokens,"reset_reason":reset_reason}), &state)
            .await.map_err(storage)?;
        tracing::info!(task_id=%self.task, agent_id=%self.agent, stream, revision=state.revision,
            prefix_items=common, previous_items=previous_len, input_items=state.logical_hashes.len(),
            input_hash=%logical_hash, "durable model request");
        request.replay = if reset_reason.is_some() { None } else { state.replay.clone().or(request.replay) };
        let result = self.dispatch(request,reservation).await;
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
    use crate::llm::{Message, Role, TransientKind};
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
    async fn media_requires_provider_bound_even_when_its_url_and_replay_are_short() {
        use std::sync::atomic::{AtomicUsize,Ordering};
        struct Media { bound: Option<u64>, calls: AtomicUsize, counts: AtomicUsize }
        #[async_trait::async_trait] impl LlmClient for Media {
            async fn input_token_bound(&self,_:&LlmRequest)->Option<u64> {
                self.counts.fetch_add(1,Ordering::Relaxed);
                self.bound
            }
            async fn complete(&self,r:LlmRequest)->Result<LlmResponse,LlmError> {
                self.calls.fetch_add(1,Ordering::Relaxed);
                assert_eq!(r.max_tokens,Some(30));
                Ok(LlmResponse{text:"ok".into(),usage:TokenUsage{input_tokens:970,output_tokens:2,..Default::default()},replay:None})
            }
        }
        let dir=tempfile::tempdir().unwrap();
        let store=Arc::new(Store::open(dir.path().join("test.db")).await.unwrap());
        let task=store.queue_task("media".into(),".",false).await.unwrap();
        let agent=AgentId::new();
        let img=json!({"type":"input_image","image_url":"file:img"});
        for hidden in [false,true] {
            let logical=if hidden {vec![json!({"role":"user","content":"image in native replay"})]}else{vec![img.clone()]};
            let replay=hidden.then(||ReplayHistory{scope:"fixture".into(),parameters:json!({}),logical_input:logical.clone(),input:vec![img.clone()],sent_len:1});
            for (bound,send) in [(None,false),(Some(1100),false),(Some(970),true)] {
                let provider=Arc::new(Media{bound,calls:AtomicUsize::new(0),counts:AtomicUsize::new(0)});
                let client=scoped_with_budget(provider.clone(),store.clone(),task,agent,Some(super::super::allowance::TaskAllowance::new(1000)),None);
                let request=LlmRequest{replay:replay.clone(),context_items:logical.clone(),model:"model".into(),system:None,messages:vec![],reasoning_effort:None,temperature:None,prompt_cache_key:None,max_tokens:None};
                assert_eq!(client.complete(request).await.is_ok(),send);
                assert_eq!(provider.counts.load(Ordering::Relaxed),1);
                assert_eq!(provider.calls.load(Ordering::Relaxed),usize::from(send));
            }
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
