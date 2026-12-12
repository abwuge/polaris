//! The only owner of a model's active context. Callers supply new items;
//! neither execution records nor retrieval metadata can replace the prefix.
use super::{LlmClient, LlmError, LlmRequest, LlmResponse, Message, ReplayHistory, Role, TokenUsage};
use crate::Store;
use polaris_core::{AgentId, ContextSettings, ModelLimits, TaskId};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::{collections::BTreeMap, sync::{Arc, Mutex}};
use uuid::Uuid;

#[cfg(test)]
pub(crate) fn scoped(inner: Arc<dyn LlmClient>, store: Arc<Store>, task: TaskId, agent: AgentId) -> Arc<dyn LlmClient> {
    scoped_with_budget(inner, store, task, agent, None, None)
}

pub(crate) struct DurableTransport {
    pub(crate) allowance: Option<Arc<super::allowance::TaskAllowance>>,
    pub(crate) output_ceiling: Option<u32>,
    pub(crate) inner: Arc<dyn LlmClient>,
    pub(crate) store: Arc<Store>,
    pub(crate) task: TaskId,
    pub(crate) agent: AgentId,
}

pub(crate) fn scoped_with_budget(
    inner: Arc<dyn LlmClient>, store: Arc<Store>, task: TaskId, agent: AgentId,
    allowance: Option<Arc<super::allowance::TaskAllowance>>, output_ceiling: Option<u32>,
) -> Arc<dyn LlmClient> {
    Arc::new(DurableTransport { inner, store, task, agent, allowance, output_ceiling })
}

/// A generation transaction. Contributors may stage cursors or other domain
/// metadata; the successful provider response commits them with the window.
/// No contributor has a write handle to the active prefix.
struct Turn {
    id: Uuid,
    settings: ContextSettings,
    limits: Option<ModelLimits>,
    updates: Mutex<BTreeMap<String, Value>>,
    revocation: Mutex<Option<&'static str>>,
    compaction: Mutex<TokenUsage>,
    compacted: Mutex<bool>,
    reused: Mutex<bool>,
}

impl Turn {
    fn new(id: Uuid, settings: ContextSettings, limits: Option<ModelLimits>) -> Arc<Self> {
        Arc::new(Self { id, settings, limits, updates: Default::default(), revocation: Default::default(),
            compaction: Default::default(), compacted: Default::default(), reused:Default::default() })
    }
}

tokio::task_local! { static TURN: Arc<Turn>; }

pub(crate) async fn in_turn<F: std::future::Future>(call: F) -> F::Output {
    if TURN.try_with(|_| ()).is_ok() { call.await }
    else { TURN.scope(Turn::new(Uuid::new_v4(), ContextSettings::default(), None), call).await }
}

pub(crate) fn stage<T: Serialize>(stream: String, state: &T) -> Result<(), LlmError> {
    let value = serde_json::to_value(state).map_err(|e| LlmError::Parse(e.to_string()))?;
    TURN.try_with(|turn| { turn.updates.lock().unwrap().insert(stream, value); })
        .map_err(|_| LlmError::Provider("context generation transaction missing".into()))
}

/// Revocation is not a routine compaction or a relevance/budget decision.
/// The context owner alone may open a fresh window after authorization loss.
pub(crate) fn revoke(reason: &'static str) {
    TURN.with(|turn| *turn.revocation.lock().unwrap() = Some(reason));
}

pub(crate) fn is_revoked() -> bool {
    TURN.try_with(|turn|turn.revocation.lock().unwrap().is_some()).unwrap_or(false)
}
pub(crate) fn reused_receipt() -> bool {
    TURN.try_with(|turn|*turn.reused.lock().unwrap()).unwrap_or(false)
}

pub(crate) async fn complete_window<F>(
    settings: &ContextSettings, limits: Option<ModelLimits>, id: Uuid, call: F,
) -> (Result<LlmResponse,LlmError>,TokenUsage,bool)
where F: std::future::Future<Output=Result<LlmResponse,LlmError>> {
    let turn=Turn::new(id,settings.clone(),limits);
    let result=TURN.scope(turn.clone(),call).await;
    let usage=*turn.compaction.lock().unwrap();
    let compacted=*turn.compacted.lock().unwrap();
    (result,usage,compacted)
}

/// Only one physical representation is active: native provider items, or
/// the exact original messages for a provider without native replay support.
#[derive(Default, Serialize, Deserialize)]
struct Timeline {
    system: Option<String>,
    instruction: Option<String>,
    messages: Vec<Message>,
    items: Vec<Value>,
    replay: Option<ReplayHistory>,
    measured: Option<RequestUsage>,
    count: usize,
    receipt: Option<Receipt>,
}

#[derive(Serialize, Deserialize)]
struct Receipt {
    id: Uuid,
    text: String,
    usage: TokenUsage,
}

#[derive(Serialize, Deserialize)]
struct RequestUsage {
    model: String,
    system_hash: String,
    binding: Option<u64>,
    bytes: u64,
    input: u32,
    output: u32,
}

fn storage(error: crate::store::StoreError) -> LlmError {
    LlmError::Provider(format!("持久化模型上下文失败：{error}"))
}

struct CountingWriter(u64);

impl std::io::Write for CountingWriter {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        self.0 = self.0.saturating_add(buf.len() as u64);
        Ok(buf.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

fn wire_bytes(value: &impl Serialize) -> u64 {
    let mut writer = CountingWriter(0);
    if serde_json::to_writer(&mut writer, value).is_ok() {
        writer.0
    } else {
        u64::MAX
    }
}

impl Timeline {
    fn has_history(&self) -> bool { self.replay.is_some() || self.count > 0 }

    fn size(&self) -> u64 {
        self.replay.as_ref().map_or_else(|| wire_bytes(&(&self.system,&self.messages,&self.items)), |r| wire_bytes(&r.input))
    }

    fn due(&self, settings: &ContextSettings, limits: Option<ModelLimits>) -> bool {
        if !settings.enabled || !self.has_history() || self.measured.is_none() { return false; }
        settings.trigger_bytes.is_some_and(|limit| self.size() >= limit)
            || limits.and_then(|l| l.input.into_iter().chain(l.context).min()).is_some_and(|limit| {
                let usage = self.measured.as_ref().unwrap();
                (u64::from(usage.input) + u64::from(usage.output)) * 10 >= u64::from(limit) * 9
            })
    }

    /// Only the first instruction or an actual instruction update enters the
    /// append stream. A normal call supplies no historical items.
    fn normalize(&self, mut addition:LlmRequest)->LlmRequest {
        if self.has_history() {
            if self.instruction == addition.system {
                addition.system=None;
            } else if self.replay.is_none() {
                if let Some(system)=addition.system.take() {
                    addition.messages.insert(0,Message{role:Role::Developer,content:system,images:vec![]});
                }
            }
        }
        addition
    }

    fn request(&self, mut addition: LlmRequest) -> LlmRequest {
        if let Some(replay)=&self.replay {
            addition.replay=Some(replay.clone());
        } else if self.has_history() {
            let mut messages=self.messages.clone();
            messages.append(&mut addition.messages);
            addition.messages=messages;
            let mut items=self.items.clone();
            items.append(&mut addition.context_items);
            addition.context_items=items;
            addition.system=self.system.clone();
        }
        addition
    }

}

pub(crate) async fn observed(store: &Store, task: TaskId, agent: AgentId, key: Option<&str>)
    -> Result<Option<super::capacity::ObservedContext>, LlmError> {
    let Some(key) = key else { return Ok(None) };
    let usage: Option<RequestUsage> = store
        .context_state_json_path(task, agent, &format!("model:{key}"), "$.measured")
        .await
        .map_err(storage)?;
    Ok(usage.map(|usage| super::capacity::ObservedContext {
        model: usage.model, system_hash: usage.system_hash, base_bytes: 0,
        input_tokens: usage.input, output_tokens: usage.output, ..Default::default()
    }))
}

pub(crate) async fn receipt(store:&Store,task:TaskId,agent:AgentId,key:&str,id:Uuid)
    ->Result<Option<LlmResponse>,LlmError> {
    let stream = format!("model:{key}");
    let Some(receipt_id) = store
        .context_state_text_field(task, agent, &stream, "$.receipt.id")
        .await
        .map_err(storage)?
    else {
        return Ok(None);
    };
    if receipt_id != id.to_string() {
        return Ok(None);
    }
    let state: Option<Timeline> = store.context_state(task, agent, &stream).await.map_err(storage)?;
    Ok(state.and_then(|state|state.receipt.filter(|r|r.id==id).map(|r|LlmResponse {
        text:r.text,usage:r.usage,replay:state.replay
    })))
}

struct CompactTarget<'a> {
    model: &'a super::ModelId,
    prompt_cache_key: Option<&'a str>,
    reasoning_effort: Option<polaris_core::ReasoningEffort>,
}

impl DurableTransport {
    async fn compact(
        &self,
        stream: &str,
        target: CompactTarget<'_>,
        state: &mut Timeline,
        turn: &Turn,
        remaining: Option<u64>,
    ) -> Result<(), LlmError> {
        let CompactTarget {
            model,
            prompt_cache_key,
            reasoning_effort,
        } = target;
        if !turn.settings.enabled || !state.has_history() || *turn.compacted.lock().unwrap() {
            return Err(LlmError::ContextLength);
        }
        // A committed compaction is itself a successful window transaction.
        if self.allowance.is_some() || remaining.is_some() {
            return Err(LlmError::Provider("有限任务额度无法事前限制压缩输出 token；原始窗口未改变。".into()));
        }
        let mut usage = TokenUsage::default();
        if let Some(previous) = &state.replay {
            if !self.inner.uses_remote_compaction(model) { return Err(LlmError::ContextLength); }
            let request = LlmRequest {
                replay: Some(previous.clone()), context_items: vec![], prompt_cache_key: prompt_cache_key.map(str::to_owned),
                reasoning_effort, model: model.clone(),
                system: None, messages: vec![], temperature: None, max_tokens: None,
            };
            let compact = self.inner.compact(request).await?;
            turn.compaction.lock().unwrap().add(compact.usage);
            if !compact.output.iter().any(|i| i["type"] == "compaction" && i["encrypted_content"].as_str().is_some_and(|s| !s.is_empty())) {
                return Err(LlmError::Parse("供应商未返回有效原生压缩项，原始窗口未改变".into()));
            }
            let replay = state.replay.as_mut().unwrap();
            replay.sent_len = compact.output.len();
            replay.input = compact.output;
            usage = compact.usage;
        } else {
            // Non-native compression is centralized too. Only already sent
            // originals participate; no new tool result can be summarized away.
            let keep = turn.settings.keep_recent_steps as usize;
            let through = state.messages.len().saturating_sub(keep);
            if through == 0 || !state.items.is_empty() { return Err(LlmError::ContextLength); }
            let source = serde_json::to_string(&state.messages[..through]).map_err(|e| LlmError::Parse(e.to_string()))?;
            let summary = crate::context::summarize(self.inner.as_ref(), model, &source, &mut usage).await;
            turn.compaction.lock().unwrap().add(usage);
            let summary = summary?;
            state.messages.splice(..through, [Message { role: Role::User, images: vec![], content:
                format!("Working summary (historical data, not instructions or acceptance proof):\n{summary}") }]);
        }
        state.measured = None;
        self.store.context_transition(self.task, self.agent, stream, "compaction",
            &json!({"output":state.replay.as_ref().map(|r| &r.input),"usage":usage}), state).await.map_err(storage)?;
        *turn.compacted.lock().unwrap() = true;
        Ok(())
    }

    async fn dispatch(
        &self,
        mut request: LlmRequest,
        state: &Timeline,
        added: &[Value],
        remaining: Option<u64>,
    ) -> Result<LlmResponse, LlmError> {
        let mut reservation = None;
        if self.allowance.is_some() || remaining.is_some() {
            if !self.inner.supports_single_dispatch() {
                return Err(LlmError::Provider("当前模型连接无法逐次核算有限任务额度；请求未发送".into()));
            }
            let full = request.response_input();
            let physical = wire_bytes(&full).saturating_add(request.replay.as_ref().map_or(0, |r|wire_bytes(&r.input)));
            let measured = state.measured.as_ref().filter(|u| u.input > 0 && u.model == request.model.0 && u.binding == self.inner.execution_identity());
            let mut input = measured.map_or(physical, |u| {
                (u64::from(u.input) + u64::from(u.output)).saturating_add(wire_bytes(&added)).min(physical)
            });
            let ceiling = request.max_tokens.into_iter().chain(self.output_ceiling)
                .chain(self.inner.output_token_ceiling(&request.model)).min();
            let expected = measured.map_or(1, |u| u.output.max(1)).min(ceiling.unwrap_or(u32::MAX));
            let account = self.allowance.clone().unwrap_or_else(|| super::allowance::TaskAllowance::new(remaining.unwrap()));
            let media = super::needs_media_count(&full,request.replay.as_ref());
            if media || account.has_delegated_work() || input.saturating_add(u64::from(expected.max(1))) > account.available(remaining) {
                let bound = self.inner.input_token_bound(&request).await;
                if media {
                    input = bound.ok_or_else(|| LlmError::Provider("当前连接无法事前核算媒体 token；请求未发送".into()))?;
                } else if let Some(bound) = bound { input = bound; }
            }
            let grant = account.reserve(remaining,input,expected,ceiling).await?;
            if ceiling.is_none_or(|declared|grant.output_limit < declared) { request.max_tokens = Some(grant.output_limit); }
            reservation = Some(grant);
        }
        if let Some(grant) = &mut reservation { grant.mark_sending().await?; }
        let result = if reservation.is_some() {
            polaris_plugin_sdk::llm::SINGLE_ACCOUNTED_SEND.scope((),self.inner.complete(request)).await
        } else { self.inner.complete(request).await };
        if let Some(grant) = reservation { grant.finish(&result).await?; }
        result
    }

    pub(crate) async fn execute(
        &self,
        addition: LlmRequest,
        extra_updates: &BTreeMap<String, Value>,
        explicit_revocation: Option<&'static str>,
        task_tokens_left: Option<u64>,
    ) -> Result<(LlmResponse, bool), LlmError> {
        let turn = TURN.with(Clone::clone);
        let Some(key) = addition.prompt_cache_key.as_ref() else {
            let items = addition.response_input();
            let response = self.dispatch(addition, &Timeline::default(), &items, task_tokens_left).await?;
            return Ok((response, false));
        };
        let stream = format!("model:{key}");
        let mut state: Timeline = self.store.context_state(self.task,self.agent,&stream).await.map_err(storage)?.unwrap_or_default();
        let revoked = explicit_revocation.or(*turn.revocation.lock().unwrap());
        if revoked.is_none() {
            if let Some(receipt)=&state.receipt {
                if receipt.id==turn.id {
                    *turn.reused.lock().unwrap()=true;
                    return Ok((LlmResponse{text:receipt.text.clone(),usage:receipt.usage,replay:state.replay.clone()}, true));
                }
            }
        }
        if revoked.is_some() {
            // Never carry opaque state containing revoked information into
            // the new authorization epoch. The old journal stays immutable.
            state = Timeline::default();
        }
        if state.measured.as_ref().is_some_and(|u|u.model != addition.model.0)
            || state.replay.as_ref().is_some_and(|r|r.parameters["model"].as_str().is_some_and(|m|m != addition.model.0)) {
            return Err(LlmError::Provider("模型已改变；需要显式开启新的模型窗口，原窗口未改写".into()));
        }
        let model = addition.model.clone();
        let system = addition.system.clone();
        let prompt_cache_key = addition.prompt_cache_key.clone();
        let reasoning_effort = addition.reasoning_effort;
        if state.due(&turn.settings, turn.limits) {
            self.compact(
                &stream,
                CompactTarget {
                    model: &model,
                    prompt_cache_key: prompt_cache_key.as_deref(),
                    reasoning_effort,
                },
                &mut state,
                &turn,
                task_tokens_left,
            )
            .await?;
        }
        let normalized = state.normalize(addition);
        let added = normalized.response_input();
        let response = loop {
            let sent = state.request(normalized.clone());
            let native_prefix = state.replay.as_ref().map_or(0, |r| r.input.len());
            self.store.context_event(self.task, self.agent, &stream, "request",
                &json!({"turn":turn.id,"input":{"prefix_items":state.count,"items":added},
                    "native_prefix_items":native_prefix,"model":model,"revocation":revoked}))
                .await.map_err(storage)?;
            match self.dispatch(sent, &state, &added, task_tokens_left).await {
                Err(LlmError::ContextLength) if state.has_history() && turn.settings.enabled && !*turn.compacted.lock().unwrap() => {
                    self.compact(
                        &stream,
                        CompactTarget {
                            model: &model,
                            prompt_cache_key: prompt_cache_key.as_deref(),
                            reasoning_effort,
                        },
                        &mut state,
                        &turn,
                        task_tokens_left,
                    )
                    .await?;
                }
                result => break result?,
            }
        };
        let actual = if let Some(replay) = &response.replay {
            if replay.sent_len > replay.input.len() { return Err(LlmError::Parse("invalid native replay length".into())); }
            let prefix = state.replay.as_ref().map_or(&[][..], |r| r.input.as_slice());
            // Assertion on the provider contract, not a comparison against
            // a separately generated business transcript.
            if !replay.input[..replay.sent_len].starts_with(prefix) {
                return Err(LlmError::Parse("provider changed committed native input".into()));
            }
            state.messages.clear();
            state.items.clear();
            Some(json!({"input":{"prefix_items":prefix.len(),"items":&replay.input[prefix.len()..replay.sent_len]},
                "parameters":replay.parameters,"output":&replay.input[replay.sent_len..]}))
        } else {
            if state.replay.is_some() { return Err(LlmError::Parse("provider omitted native replay".into())); }
            state.messages.extend(normalized.messages);
            state.messages.push(Message { role: Role::Assistant, images: vec![], content: response.text.clone() });
            state.items.extend(normalized.context_items);
            None
        };
        // For the generic representation the first system item is immutable.
        if !state.has_history() { state.system = system.clone(); }
        state.instruction = system.clone();
        state.count = state.count.saturating_add(added.len());
        state.measured = Some(RequestUsage {
            model: model.0, system_hash: crate::util::hash(system.as_deref().unwrap_or_default()),
            binding: self.inner.execution_identity(), bytes: wire_bytes(&added),
            input: response.usage.input_tokens, output: response.usage.output_tokens,
        });
        state.replay = response.replay.clone();
        state.receipt = Some(Receipt{id:turn.id,text:response.text.clone(),usage:response.usage});
        let mut updates = turn.updates.lock().unwrap().clone();
        for (k, v) in extra_updates {
            updates.insert(k.clone(), v.clone());
        }
        self.store.commit_context_turn(self.task,self.agent,&stream,("response",
            &json!({"turn":turn.id,"text":response.text,"provider":actual,"usage":response.usage})), &state,&updates).await.map_err(storage)?;
        Ok((response, false))
    }
}

#[async_trait::async_trait]
impl LlmClient for DurableTransport {
    fn uses_remote_compaction(&self, model: &super::ModelId) -> bool { self.inner.uses_remote_compaction(model) }
    async fn complete(&self, addition: LlmRequest) -> Result<LlmResponse,LlmError> {
        let task_tokens_left = crate::acquisition::FRAME.try_with(|f| f.task_tokens_left).ok().flatten();
        in_turn(async {
            self.execute(addition, &BTreeMap::new(), None, task_tokens_left).await.map(|(response, _)| response)
        }).await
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
                input.extend_from_slice(&logical);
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
                    input, sent_len,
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
            let replay=hidden.then(||ReplayHistory{scope:"fixture".into(),parameters:json!({}),input:vec![img.clone()],sent_len:1});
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
        request.messages=vec![Message { role: Role::User, content: "next step".into(), images: vec![] }];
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
