//! The only owner of a model's active context. Callers supply new items;
//! neither execution records nor retrieval metadata can replace the prefix.
mod window;
pub(crate) use window::SharedWindow;

use super::{LlmClient, LlmError, LlmRequest, LlmResponse, Message, ReplayHistory, Role, TokenUsage};
use crate::Store;
use polaris_core::{AgentId, ContextSettings, ModelLimits, TaskId};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::OnceLock;
use std::{collections::{BTreeMap, HashMap}, sync::{Arc, Mutex}};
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
    cache: Mutex<HashMap<String, Timeline>>,
}

impl DurableTransport {
    pub(crate) fn new(
        inner: Arc<dyn LlmClient>, store: Arc<Store>, task: TaskId, agent: AgentId,
        allowance: Option<Arc<super::allowance::TaskAllowance>>, output_ceiling: Option<u32>,
    ) -> Self {
        Self { inner, store, task, agent, allowance, output_ceiling, cache: Mutex::default() }
    }
}

pub(crate) fn scoped_with_budget(
    inner: Arc<dyn LlmClient>, store: Arc<Store>, task: TaskId, agent: AgentId,
    allowance: Option<Arc<super::allowance::TaskAllowance>>, output_ceiling: Option<u32>,
) -> Arc<dyn LlmClient> {
    Arc::new(DurableTransport::new(inner, store, task, agent, allowance, output_ceiling))
}

/// A generation transaction. Contributors may stage cursors or other domain
/// metadata; the successful provider response commits them with the window.
/// No contributor has a write handle to the active prefix.
pub(crate) struct Turn {
    id: Uuid,
    settings: ContextSettings,
    limits: Option<ModelLimits>,
    allow_parallel_calls: bool,
    updates: Mutex<BTreeMap<String, Value>>,
    revocation: Mutex<Option<&'static str>>,
    cache_route: Mutex<Option<String>>,
    // Costs outside the model receipt. Only a committed compaction changes
    // the active window and sets `compacted`.
    extra_usage: Mutex<TokenUsage>,
    compacted: Mutex<bool>,
    reused: Mutex<bool>,
    review_delta: OnceLock<ReviewDelta>,
    settling: AtomicBool,
}

impl Turn {
    pub(crate) fn new(id: Uuid, settings: ContextSettings, limits: Option<ModelLimits>) -> Arc<Self> {
        Arc::new(Self { id, settings, limits, allow_parallel_calls: false, updates: Default::default(), revocation: Default::default(),
            cache_route: Default::default(), extra_usage: Default::default(), compacted: Default::default(), reused:Default::default(),
            review_delta: OnceLock::new(), settling: AtomicBool::new(false) })
    }

    pub(crate) fn with_parallel_calls(id: Uuid, settings: ContextSettings, limits: Option<ModelLimits>) -> Arc<Self> {
        Arc::new(Self { id, settings, limits, allow_parallel_calls: true, updates: Default::default(), revocation: Default::default(),
            cache_route: Default::default(), extra_usage: Default::default(), compacted: Default::default(), reused:Default::default(),
            review_delta: OnceLock::new(), settling: AtomicBool::new(false) })
    }

    pub(crate) fn settling(&self) -> bool {
        self.settling.load(Ordering::Relaxed)
    }

    pub(crate) async fn complete<F>(
        self: Arc<Self>, call: F,
    ) -> (Result<LlmResponse, LlmError>, TokenUsage, bool)
    where
        F: std::future::Future<Output = Result<LlmResponse, LlmError>>,
    {
        let result = TURN.scope(self.clone(), call).await;
        let usage = *self.extra_usage.lock().unwrap();
        let compacted = *self.compacted.lock().unwrap();
        (result, usage, compacted)
    }
}

tokio::task_local! { static TURN: Arc<Turn>; }

/// A paid lookup can precede a generation with no authoritative usage.
/// Preserve that unknown bill while reporting the lookup independently.
pub(crate) fn record_embedding_usage(tokens: u32) {
    if tokens == 0 { return; }
    let _ = TURN.try_with(|turn| {
        let mut usage = turn.extra_usage.lock().unwrap();
        usage.embedding_tokens = usage.embedding_tokens.saturating_add(tokens);
    });
}

pub(crate) async fn in_turn<F: std::future::Future>(call: F) -> F::Output {
    if TURN.try_with(|_| ()).is_ok() { call.await }
    else { TURN.scope(Turn::new(Uuid::new_v4(), ContextSettings::default(), None), call).await }
}

pub(crate) fn stage<T: Serialize>(stream: String, state: &T) -> Result<(), LlmError> {
    let value = serde_json::to_value(state).map_err(|e| LlmError::Parse(e.to_string()))?;
    TURN.try_with(|turn| { turn.updates.lock().unwrap().insert(stream, value); })
        .map_err(|_| LlmError::Provider("context generation transaction missing".into()))
}

/// Propose a cross-session physical `prompt_cache_key` for a fresh durable
/// window while keeping the role's local SQLite context stream isolated.
pub(crate) fn stage_cache_route(prompt_cache_key: String) {
    let _ = TURN.try_with(|turn| {
        *turn.cache_route.lock().unwrap() = Some(prompt_cache_key);
    });
}

// Only the owner of the actual dispatch window can tell whether a review's
// preceding check decision is still present. Keep the complete message as
// the default, including for clients that do not use this transport.
struct ReviewDelta {
    previous: Uuid,
    full: String,
    update: String,
}

pub(crate) fn stage_review_delta(previous: Uuid, full: &str, update: String) {
    TURN.with(|turn| {
        turn.review_delta.get_or_init(|| ReviewDelta { previous, full: full.to_owned(), update });
    });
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
    Turn::new(id, settings.clone(), limits).complete(call).await
}

pub(crate) async fn complete_discovery_window<F>(
    settings: &ContextSettings, limits: Option<ModelLimits>, id: Uuid, call: F,
) -> (Result<LlmResponse,LlmError>,TokenUsage,bool)
where F: std::future::Future<Output=Result<LlmResponse,LlmError>> {
    Turn::with_parallel_calls(id, settings.clone(), limits).complete(call).await
}

/// Only one physical representation is active: native provider items, or
/// the exact original messages for a provider without native replay support.
#[derive(Default, Serialize, Deserialize)]
struct Timeline {
    version: Uuid,
    // The provider's cache lineage can be common while every branch retains
    // its own role-local stream, turn receipts and contributor cursors.
    #[serde(skip_serializing_if = "Option::is_none")]
    shared_cache: Option<Uuid>,
    /// Stable cross-session provider-facing `prompt_cache_key` resolved from
    /// the logical context tree + physical cache domain on a fresh window.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    routed_cache_key: Option<String>,
    #[serde(skip)]
    system: Option<String>,
    instruction_hash: Option<String>,
    #[serde(skip)]
    messages: Vec<Message>,
    #[serde(skip)]
    items: Vec<Value>,
    #[serde(skip)]
    replay: Option<ReplayHistory>,
    measured: Option<RequestUsage>,
    count: usize,
    receipt: Option<Receipt>,
}

#[derive(Serialize, Deserialize)]
struct Receipt {
    id: Uuid,
    #[serde(skip_serializing_if = "Option::is_none")]
    call: Option<super::FunctionCall>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    calls: Vec<super::FunctionCall>,
    text: String,
    usage: TokenUsage,
}

impl Receipt {
    fn from_response(id: Uuid, response: &LlmResponse) -> Self {
        Self {
            id,
            call: response.tool_calls.first().cloned(),
            calls: if response.tool_calls.len() > 1 {
                response.tool_calls.clone()
            } else {
                Vec::new()
            },
            text: response.text.clone(),
            usage: response.usage,
        }
    }

    fn tool_calls(&self) -> Vec<super::FunctionCall> {
        if !self.calls.is_empty() {
            self.calls.clone()
        } else {
            self.call.clone().into_iter().collect()
        }
    }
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

pub(crate) fn extract_function_call_output_text(item: &Value) -> String {
    if let Some(text) = item["output"].as_str() {
        return text.to_owned();
    }
    if let Some(parts) = item["output"].as_array() {
        return parts
            .iter()
            .filter(|part| part["type"] == "input_text")
            .filter_map(|part| part["text"].as_str())
            .collect::<Vec<_>>()
            .join("\n");
    }
    String::new()
}

fn is_screenshot_output_item(item: &Value) -> bool {
    item["type"] == "function_call_output"
        && item["output"]
            .as_array()
            .is_some_and(|parts| parts.iter().any(|part| part["type"] == "input_image"))
}

fn count_context_screenshot_frames(items: &[Value]) -> usize {
    items.iter().filter(|item| is_screenshot_output_item(item)).count()
}

/// Folds older `input_image` parts inside `ReplayHistory` `function_call_output` items,
/// retaining only the most recent `max_recent_frames` frames verbatim.
/// Resets `replay.sent_len = 0` whenever folding occurs so incremental transports
/// (such as `responses_ws`) never reuse an unfolded prefix.
pub fn fold_old_replay_screenshots(replay: &mut ReplayHistory, max_recent_frames: usize) -> bool {
    let mut seen_frames = 0usize;
    let mut folded = false;
    for item in replay.input.iter_mut().rev() {
        if item["type"] != "function_call_output" {
            continue;
        }
        let Some(parts) = item.get_mut("output").and_then(Value::as_array_mut) else {
            continue;
        };
        if !parts.iter().any(|part| part["type"] == "input_image") {
            continue;
        }
        seen_frames += 1;
        if seen_frames > max_recent_frames {
            for part in parts.iter_mut() {
                if part["type"] == "input_image" {
                    *part = json!({
                        "type": "input_text",
                        "text": "[历史截图已折叠，仅保留最近 2 帧原图]"
                    });
                    folded = true;
                }
            }
        }
    }
    if folded {
        replay.sent_len = 0;
    }
    folded
}

fn fold_old_message_screenshots(
    history: &mut [Message],
    incoming: &[Message],
    max_recent_frames: usize,
) -> bool {
    let is_tool_screenshot = |m: &Message| {
        m.role == Role::User && m.content.starts_with("step ") && !m.images.is_empty()
    };
    let mut seen_frames = incoming.iter().filter(|m| is_tool_screenshot(m)).count();
    let mut folded = false;
    for message in history.iter_mut().rev() {
        if !is_tool_screenshot(message) {
            continue;
        }
        seen_frames += 1;
        if seen_frames > max_recent_frames {
            message.images.clear();
            message
                .content
                .push_str("\n[历史截图已折叠，仅保留最近 2 帧原图]");
            folded = true;
        }
    }
    folded
}

impl Timeline {
    fn has_history(&self) -> bool { self.replay.is_some() || self.count > 0 }

    fn size(&self) -> u64 {
        self.replay.as_ref().map_or_else(|| wire_bytes(&(&self.system,&self.messages,&self.items)), |r| wire_bytes(&r.input))
    }

    fn due(&self, settings: &ContextSettings, limits: Option<ModelLimits>, threshold_pct: u32) -> bool {
        if !settings.enabled || !self.has_history() || self.measured.is_none() { return false; }
        settings.trigger_bytes.is_some_and(|limit| self.size() >= limit)
            || limits.and_then(|l| l.input.into_iter().chain(l.context).min()).is_some_and(|limit| {
                let usage = self.measured.as_ref().unwrap();
                (u64::from(usage.input) + u64::from(usage.output)) * 100 >= u64::from(limit) * u64::from(threshold_pct)
            })
    }

    /// Only the first instruction or an actual instruction update enters the
    /// append stream. A normal call supplies no historical items.
    fn normalize(&self, mut addition: LlmRequest, instruction_hash: &Option<String>) -> LlmRequest {
        for item in &mut addition.context_items {
            if item["type"] != "function_call_output" { continue; }
            // A revocation or a crash between dispatch and stream completion
            // can remove the call. Never send an orphaned call ID upstream.
            let paired = self.replay.as_ref().is_some_and(|history| {
                history.input[history.sent_len..].iter().any(|call|
                    call["type"] == "function_call" && call["call_id"] == item["call_id"])
            });
            if !paired {
                let text = extract_function_call_output_text(item);
                *item = json!({"role":"user","content":format!("Prior tool observation: {text}")});
            }
        }
        if self.has_history() {
            if &self.instruction_hash == instruction_hash {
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
    let receipt: Option<Receipt> = store
        .context_state_json_path(task, agent, &stream, "$.receipt")
        .await.map_err(storage)?;
    Ok(receipt.filter(|r| r.id == id).map(|r| LlmResponse { tool_calls: r.tool_calls(),
        text: r.text, usage: r.usage, replay: None,
    }))
}

/// Preserve instructions and the unmodified tail. Opaque reasoning belongs
/// to the following message and must never enter a textual summary request.
fn native_summary_source(input: &[Value], keep: usize) -> Result<(usize, String), LlmError> {
    let through = input.iter().enumerate().rev()
        .filter(|(_, item)| matches!(item["role"].as_str(), Some("user" | "assistant"))
            || item["type"] == "function_call_output")
        .nth(keep)
        .map(|(index, _)| index + 1)
        .ok_or(LlmError::ContextLength)?;
    let mut messages = Vec::new();
    for item in &input[..through] {
        match item["role"].as_str() {
            Some("developer" | "system") => continue,
            Some("user" | "assistant") => messages.push(item),
            None if item["type"] == "reasoning" => continue,
            None if matches!(item["type"].as_str(), Some("function_call" | "function_call_output")) => messages.push(item),
            _ => return Err(LlmError::ContextLength),
        }
    }
    let source = serde_json::to_string(&messages).map_err(|e| LlmError::Parse(e.to_string()))?;
    Ok((through, source))
}

struct CompactTarget<'a> {
    model: &'a super::ModelId,
    prompt_cache_key: Option<&'a str>,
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
        } = target;
        if !turn.settings.enabled || !state.has_history() || *turn.compacted.lock().unwrap() {
            return Err(LlmError::ContextLength);
        }
        // A committed compaction is itself a successful window transaction.
        if self.allowance.is_some() || remaining.is_some() {
            return Err(LlmError::Provider("有限任务额度无法事前限制压缩输出 token；原始窗口未改变。".into()));
        }
        // The reply to this call is in the next input batch. Keep the entire
        // last response (including encrypted reasoning) outside compaction
        // until both halves of the exchange have been committed.
        let pending = state.replay.as_mut().and_then(|history| {
            history.input[history.sent_len..].iter().any(|item| item["type"] == "function_call")
                .then(|| history.input.split_off(history.sent_len))
        });
        let mut usage = TokenUsage::default();
        if let Some(previous) = state.replay.as_ref().filter(|_| self.inner.uses_remote_compaction(model)) {
            let request = LlmRequest { tools: vec![],
                replay: Some(previous.clone()), context_items: vec![], prompt_cache_key: prompt_cache_key.map(str::to_owned),
                model: model.clone(),
                system: None, messages: vec![], temperature: None, max_tokens: None,
            };
            let compact = self.inner.compact(request).await?;
            turn.extra_usage.lock().unwrap().add(compact.usage);
            if !compact.output.iter().any(|i| i["type"] == "compaction" && i["encrypted_content"].as_str().is_some_and(|s| !s.is_empty())) {
                return Err(LlmError::Parse("供应商未返回有效原生压缩项，原始窗口未改变".into()));
            }
            let replay = state.replay.as_mut().unwrap();
            replay.sent_len = compact.output.len();
            replay.input = compact.output;
            usage = compact.usage;
        } else {
            // Responses is also used by models without a native compact endpoint.
            let keep = turn.settings.keep_recent_steps as usize;
            let (through, source) = if let Some(replay) = &state.replay {
                native_summary_source(&replay.input, keep)?
            } else {
                let through = state.messages.len().saturating_sub(keep);
                if through == 0 || !state.items.is_empty() { return Err(LlmError::ContextLength); }
                let source = serde_json::to_string(&state.messages[..through])
                    .map_err(|e| LlmError::Parse(e.to_string()))?;
                (through, source)
            };
            // Internal summaries never belong in the role's live reply.
            let summary = super::STREAM_SINK.scope(Arc::new(|_| {}),
                crate::context::summarize(self.inner.as_ref(), model, &source, &mut usage)).await;
            turn.extra_usage.lock().unwrap().add(usage);
            let content = format!("Working summary (historical data, not instructions or acceptance proof):\n{}", summary?);
            if let Some(replay) = &mut state.replay {
                let mut tail = replay.input.split_off(through);
                replay.input.retain(|item| matches!(item["role"].as_str(), Some("developer" | "system")));
                replay.input.push(json!({"role":"user", "content":content}));
                replay.input.append(&mut tail);
                replay.sent_len = replay.input.len();
            } else {
                state.messages.splice(..through, [Message { role: Role::User, images: vec![], content }]);
            }
        }
        if let (Some(history), Some(pending)) = (&mut state.replay, pending) {
            history.input.extend(pending);
        }
        state.measured = None;
        let event = json!({"output":state.replay.as_ref().map(|r| &r.input),"usage":usage});
        self.commit_window(stream, ("compaction", &event), state, &BTreeMap::new(), None).await?;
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
            let schema_bytes = if request.tools.is_empty() { 0 } else { wire_bytes(&request.tools) };
            let physical = wire_bytes(&full).saturating_add(schema_bytes).saturating_add(request.replay.as_ref().map_or(0, |r|wire_bytes(&r.input)));
            let same_tools = state.replay.as_ref().is_none_or(|r| r.parameters["tools"].as_array().map(Vec::as_slice).unwrap_or_default() == request.tools);
            let measured = state.measured.as_ref().filter(|u| same_tools && u.input > 0 && u.model == request.model.id && u.binding == self.inner.execution_identity());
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
        // A retry (including one after remote compaction) is another live stream.
        TURN.with(|turn| turn.settling.store(false, Ordering::Relaxed));
        let result = if reservation.is_some() {
            polaris_plugin_sdk::llm::SINGLE_ACCOUNTED_SEND.scope((),self.inner.complete(request)).await
        } else { self.inner.complete(request).await };
        // After the provider returns, settlement can take SQLite's writer
        // lock for usage or the model receipt. Never park that future behind
        // the executor's own write. No await may precede this transition.
        TURN.with(|turn| turn.settling.store(true, Ordering::Relaxed));
        if let Some(grant) = reservation { grant.finish(&result).await?; }
        result
    }

    pub(crate) async fn execute(
        &self,
        mut addition: LlmRequest,
        extra_updates: &BTreeMap<String, Value>,
        explicit_revocation: Option<&'static str>,
        task_tokens_left: Option<u64>,
    ) -> Result<(LlmResponse, bool), LlmError> {
        let turn = TURN.with(Clone::clone);
        let Some(key) = addition.prompt_cache_key.as_ref() else {
            if let Some(replay) = &mut addition.replay {
                let incoming_frames = count_context_screenshot_frames(&addition.context_items);
                let keep =
                    crate::tools::MAX_RECENT_SCREENSHOT_FRAMES.saturating_sub(incoming_frames);
                fold_old_replay_screenshots(replay, keep);
            }
            let items = addition.response_input();
            let response = self.dispatch(addition, &Timeline::default(), &items, task_tokens_left).await?;
            return Ok((response, false));
        };
        let stream = format!("model:{key}");
        let revoked = explicit_revocation.or(*turn.revocation.lock().unwrap());
        let mut state = self.window(&stream, revoked.is_some()).await?;
        if let Some(receipt) = state.receipt.as_ref().filter(|r| r.id == turn.id) {
            *turn.reused.lock().unwrap() = true;
            let response = LlmResponse { tool_calls: receipt.tool_calls(), text: receipt.text.clone(), usage: receipt.usage, replay: None };
            self.cache.lock().unwrap().insert(stream, state);
            return Ok((response, true));
        }
        if state.measured.as_ref().is_some_and(|u|u.model != addition.model.id)
            || state.replay.as_ref().is_some_and(|r|r.parameters["model"].as_str().is_some_and(|m|m != addition.model.id)) {
            return Err(LlmError::Provider("模型已改变；需要显式开启新的模型窗口，原窗口未改写".into()));
        }
        let mut addition = addition;
        if let Some(id) = state.shared_cache {
            addition.prompt_cache_key = Some(SharedWindow::key(id));
        } else if let Some(route) = &state.routed_cache_key {
            addition.prompt_cache_key = Some(route.clone());
        } else if !state.has_history() {
            if let Some(route) = turn.cache_route.lock().unwrap().clone() {
                state.routed_cache_key = Some(route.clone());
                addition.prompt_cache_key = Some(route);
            }
        }
        let model = addition.model.clone();
        let instruction_hash = addition.system.as_deref().map(crate::util::hash);
        let prompt_cache_key = addition.prompt_cache_key.clone();
        let transport = crate::profile::client_transport(self.inner.as_ref());
        let role = if stream.starts_with("qa:") {
            polaris_core::AgentRole::QualityGate
        } else {
            self.store
                .agent(self.task, self.agent)
                .await
                .map(|node| node.role)
                .unwrap_or(polaris_core::AgentRole::Executor)
        };
        let resolved_profile = self.store.resolve_profile_for(
            &model.id,
            self.inner.provider_protocol(),
            role,
            transport,
        );
        if state.due(&turn.settings, turn.limits, resolved_profile.knobs.compact_at_pct) {
            self.compact(
                &stream,
                CompactTarget {
                    model: &model,
                    prompt_cache_key: prompt_cache_key.as_deref(),
                },
                &mut state,
                &turn,
                task_tokens_left,
            )
            .await?;
            self.store
                .record_behavior_event(crate::calibration::BehaviorEventInput {
                    task_id: self.task,
                    workspace: String::new(),
                    agent_id: Some(self.agent),
                    role,
                    connection_id: String::new(),
                    model: model.id.clone(),
                    transport,
                    profile: resolved_profile.profile,
                    kind: crate::calibration::BehaviorEventKind::Compaction,
                    detail: None,
                })
                .await;
        }
        let mut normalized = state.normalize(addition, &instruction_hash);
        let original = turn.review_delta.get().and_then(|delta| {
            // Compaction retains the receipt for recovery but clears measured.
            if state.measured.is_none() || state.receipt.as_ref()?.id != delta.previous {
                return None;
            }
            let (index, message) = normalized.messages.iter_mut().enumerate().find(|(_, m)|
                m.role == Role::User && m.content == delta.full
            )?;
            Some((index, std::mem::replace(&mut message.content, delta.update.clone())))
        });
        let mut folded_history = false;
        if let Some(replay) = &mut state.replay {
            let incoming_frames = count_context_screenshot_frames(&normalized.context_items);
            let keep =
                crate::tools::MAX_RECENT_SCREENSHOT_FRAMES.saturating_sub(incoming_frames);
            if fold_old_replay_screenshots(replay, keep) {
                folded_history = true;
            }
        } else if !state.messages.is_empty()
            && fold_old_message_screenshots(
                &mut state.messages,
                &normalized.messages,
                crate::tools::MAX_RECENT_SCREENSHOT_FRAMES,
            )
        {
            folded_history = true;
        }
        let mut added = normalized.response_input();
        let mut response = loop {
            let sent = state.request(normalized.clone());
            let native_prefix = state.replay.as_ref().map_or(0, |r| r.input.len());
            self.store.context_event(self.task, self.agent, &stream, "request",
                &json!({"turn":turn.id,"input":{"prefix_items":state.count,"items":added},
                    "native_prefix_items":native_prefix,"model":model.id,"reasoning_effort":model.effort,"revocation":revoked}))
                .await.map_err(storage)?;
            match self.dispatch(sent, &state, &added, task_tokens_left).await {
                Err(LlmError::ContextLength) if state.has_history() && turn.settings.enabled && !*turn.compacted.lock().unwrap() => {
                    self.compact(
                        &stream,
                        CompactTarget {
                            model: &model,
                            prompt_cache_key: prompt_cache_key.as_deref(),
                        },
                        &mut state,
                        &turn,
                        task_tokens_left,
                    )
                    .await?;
                    if let Some((index, full)) = &original {
                        normalized.messages[*index].content.clone_from(full);
                        added = normalized.response_input();
                    }
                }
                result => break result?,
            }
        };
        // The execution ledger accepts one call per decision unless the caller
        // explicitly runs a parallel read-only discovery window. Never commit
        // several IDs to native history while saving just the first one in
        // the receipt. Recovery must see either the entire turn or none of it.
        if response.tool_calls.len() > 1 && !turn.allow_parallel_calls {
            return Err(LlmError::Incomplete { usage: Some(response.usage) });
        }
        let offset = (revoked.is_none() && !folded_history).then(|| state.offset(response.replay.as_ref()));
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
        if !state.has_history() && response.replay.is_none() { state.system = normalized.system; }
        state.instruction_hash = instruction_hash;
        state.count = state.count.saturating_add(added.len());
        state.measured = Some(RequestUsage {
            model: model.id, system_hash: state.instruction_hash.clone().unwrap_or_else(|| crate::util::hash("")),
            binding: self.inner.execution_identity(), bytes: wire_bytes(&added),
            input: response.usage.input_tokens, output: response.usage.output_tokens,
        });
        // Replay belongs to the transport. Callers consume only text and usage.
        state.replay = response.replay.take();
        state.receipt = Some(Receipt::from_response(turn.id, &response));
        let mut updates = turn.updates.lock().unwrap().clone();
        for (k, v) in extra_updates {
            updates.insert(k.clone(), v.clone());
        }
        let event = json!({"turn":turn.id,"text":response.text,"provider":actual,"usage":response.usage});
        self.commit_window(&stream, ("response", &event), &mut state, &updates, offset).await?;
        self.cache.lock().unwrap().insert(stream, state);
        Ok((response, false))
    }
}

#[async_trait::async_trait]
impl LlmClient for DurableTransport {
    fn agent(&self) -> Option<&dyn polaris_plugin_sdk::agent::AgentClient> {
        self.inner.agent()
    }
    fn provider_protocol(&self) -> Option<&str> { self.inner.provider_protocol() }
    fn supports_native_tools(&self) -> bool { self.inner.supports_native_tools() }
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
            Ok(LlmResponse { tool_calls: vec![],
                text: "completed output".into(), usage: TokenUsage::default(),
                replay: Some(ReplayHistory {
                    scope: "fixture".into(), parameters: json!({"model":"test"}),
                    input, sent_len,
                }),
            })
        }
    }

    #[test]
    fn native_summary_keeps_call_output_together_and_ignores_private_reasoning() {
        let input=vec![
            json!({"role":"user","content":"goal"}),
            json!({"type":"reasoning","encrypted_content":"opaque"}),
            json!({"type":"function_call","call_id":"a","name":"read","arguments":"{}"}),
            json!({"type":"function_call_output","call_id":"a","output":"first result"}),
            json!({"type":"function_call","call_id":"b","name":"read","arguments":"{}"}),
            json!({"type":"function_call_output","call_id":"b","output":"second result"}),
        ];
        let (end, summary) = native_summary_source(&input, 1).unwrap();
        assert_eq!(end,4);
        assert!(summary.contains("first result"));
        assert!(!summary.contains("opaque"));
        assert!(!summary.contains("second result"));
    }

    #[tokio::test]
    async fn responses_without_remote_compaction_summarize_visible_messages_and_keep_recent_items() {
        struct Compatible(super::super::native_fixture::NativeFixture);
        #[async_trait::async_trait]
        impl LlmClient for Compatible {
            async fn complete(&self, request: LlmRequest) -> Result<LlmResponse, LlmError> {
                self.0.complete(request).await
            }
        }
        let dir = tempfile::tempdir().unwrap();
        let store = Arc::new(Store::open(dir.path().join("test.db")).await.unwrap());
        let task = store.queue_task("summary".into(), ".", false).await.unwrap();
        let provider = Arc::new(Compatible(Default::default()));
        let client = scoped(provider.clone(), store, task, AgentId::new());
        let mut request = LlmRequest { tools: vec![],
            replay: None, context_items: vec![], prompt_cache_key: Some("stable".into()),
            model: super::super::ModelId::new("other").with_effort(polaris_core::ReasoningEffort::new("deep").unwrap()), system: Some("keep instructions".into()),
            messages: vec![Message { role: Role::User, content: "old observation".repeat(30), images: vec![] }],
            temperature: None, max_tokens: None,
        };
        client.complete(request.clone()).await.unwrap();
        let original = provider.0.windows.lock().unwrap()[0].clone();
        request.messages[0].content = "unsent result".into();
        let settings = ContextSettings { enabled: true, trigger_bytes: Some(1), keep_recent_steps: 1 };
        let (result, usage, compacted) = complete_window(&settings, None, Uuid::new_v4(), client.complete(request)).await;
        result.unwrap();
        assert!(compacted);
        assert_eq!(usage.total(), 110);
        let requests = provider.0.requests.lock().unwrap();
        assert_eq!(requests.len(), 3);
        let summary = &requests[1];
        assert_eq!(summary.model.id, "other");
        assert!(requests.iter().all(|request| request.model.effort.as_str() == "deep"));
        assert!(summary.replay.is_none());
        assert!(summary.messages[0].content.contains("old observation"));
        assert!(!summary.messages[0].content.contains("unsent result"));
        assert!(!summary.messages[0].content.contains("encrypted_content"));
        let compacted = &requests[2].replay.as_ref().unwrap().input;
        assert_eq!(compacted[0], original.input[0]);
        assert!(compacted[1]["content"].as_str().unwrap().contains("Working summary"));
        assert_eq!(compacted[2..], original.input[2..]);
        assert_eq!(requests[2].messages[0].content, "unsent result");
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
                Ok(LlmResponse{ tool_calls: vec![],text:"ok".into(),usage:TokenUsage{input_tokens:970,output_tokens:2,..Default::default()},replay:None})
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
                let request=LlmRequest{ tools: vec![],replay:replay.clone(),context_items:logical.clone(),model:"model".into(),system:None,messages:vec![],temperature:None,prompt_cache_key:None,max_tokens:None};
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
        let mut request = LlmRequest { tools: vec![],
            replay: None, context_items: vec![], prompt_cache_key: Some("stable".into()),
            model: "test".into(), system: Some("original system".into()),
            messages: vec![Message { role: Role::User, content: "original goal".into(), images: vec![] }],
            temperature: None, max_tokens: None,
        };
        let store = Arc::new(Store::open(&path).await.unwrap());
        let goal = Goal { id: GoalId::new(), text: "task".into() };
        store.put_goal(&goal).await.unwrap();
        store.put_task(&TaskState { id: task, goal_id: goal.id, status: TaskStatus::Running }, "/tmp").await.unwrap();
        let first = scoped(Arc::new(Provider { expected: None, fail: false }), store.clone(), task, agent);
        first.complete(request.clone()).await.unwrap();
        let read = |store: Arc<Store>| async move {
            let reader = DurableTransport::new(Arc::new(Provider { expected: None, fail: false }),
                store, task, agent, None, None);
            reader.window("model:stable", false).await.unwrap().replay.unwrap()
        };
        let committed = read(store.clone()).await;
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
        resumed.complete(request).await.unwrap();
        let result = read(store.clone()).await;
        assert!(result.input.starts_with(&committed.input));
        assert_eq!(result.input[committed.input.len()]["content"], "next step");
        let events: Vec<String> = sqlx::query_scalar(
            "SELECT kind FROM context_events WHERE task_id=? AND agent_id=? ORDER BY seq"
        ).bind(task.to_string()).bind(agent.to_string()).fetch_all(&store.pool).await.unwrap();
        assert_eq!(events, ["request", "response", "request", "request", "response"]);
    }

    #[tokio::test]
    async fn assistant_scoped_compact_at_pct_override_applies_and_records_assistant_role() {
        struct MeteredProvider;

        #[async_trait::async_trait]
        impl LlmClient for MeteredProvider {
            fn supports_native_tools(&self) -> bool {
                true
            }
            async fn complete(&self, _req: LlmRequest) -> Result<LlmResponse, LlmError> {
                Ok(LlmResponse {
                    text: "ok".into(),
                    tool_calls: vec![],
                    usage: TokenUsage {
                        input_tokens: 75,
                        output_tokens: 5,
                        cached_input_tokens: None,
                        embedding_tokens: 0,
                    },
                    replay: None,
                })
            }
        }

        let dir = tempfile::tempdir().unwrap();
        let store = Arc::new(Store::open(dir.path().join("compact.db")).await.unwrap());
        let goal = Goal { id: GoalId::new(), text: "assistant compact".into() };
        store.put_goal(&goal).await.unwrap();
        let task = TaskId::new();
        store
            .put_task(&TaskState { id: task, goal_id: goal.id, status: TaskStatus::Running }, "/ws-compact")
            .await
            .unwrap();
        let assistant = AgentId::new();
        store
            .put_agent(&polaris_core::AgentNode {
                id: assistant,
                task_id: task,
                parent_id: None,
                role: polaris_core::AgentRole::Assistant,
                model_binding: None,
                title: "Assistant".into(),
                instruction: String::new(),
                verification: Default::default(),
                status: polaris_core::AgentStatus::Running,
                wait_reason: None,
                wait_target: None,
                result: String::new(),
            })
            .await
            .unwrap();
        let executor = AgentId::new();
        store
            .put_agent(&polaris_core::AgentNode {
                id: executor,
                task_id: task,
                parent_id: Some(assistant),
                role: polaris_core::AgentRole::Executor,
                model_binding: None,
                title: "Executor".into(),
                instruction: String::new(),
                verification: Default::default(),
                status: polaris_core::AgentStatus::Running,
                wait_reason: None,
                wait_target: None,
                result: String::new(),
            })
            .await
            .unwrap();

        // Apply compact_at_pct=75 specifically on (model-c, assistant, functions) while global default stays 90.
        store
            .apply_calibration(
                polaris_core::ProfileScopeKey {
                    model: "model-c".into(),
                    role: polaris_core::AgentRole::Assistant,
                    transport: polaris_core::ExecutionTransport::Functions,
                },
                polaris_core::ExecutionKnobOverrides {
                    compact_at_pct: Some(75),
                    ..Default::default()
                },
                "lower assistant compaction threshold".into(),
            )
            .await
            .unwrap();

        let provider = Arc::new(MeteredProvider);
        let settings = ContextSettings {
            enabled: true,
            keep_recent_steps: 1,
            trigger_bytes: None,
        };
        let limits = Some(ModelLimits { context: Some(100), input: None, output: None });

        let make_req = |msg: &str| LlmRequest {
            tools: vec![],
            replay: None,
            context_items: vec![],
            prompt_cache_key: Some("stable".into()),
            model: "model-c".into(),
            system: Some("sys".into()),
            messages: vec![Message { role: Role::User, content: msg.into(), images: vec![] }],
            temperature: None,
            max_tokens: None,
        };

        // Assistant node: turn 2 sees 80/100 (80%) >= 75% override -> compacts & records role = assistant.
        let assistant_client = scoped(provider.clone(), store.clone(), task, assistant);
        let (res1, _, compacted1) = Turn::new(Uuid::new_v4(), settings.clone(), limits)
            .complete(assistant_client.complete(make_req("turn 1")))
            .await;
        res1.unwrap();
        assert!(!compacted1);
        let (res2, _, compacted2) = Turn::new(Uuid::new_v4(), settings.clone(), limits)
            .complete(assistant_client.complete(make_req("turn 2")))
            .await;
        res2.unwrap();
        assert!(compacted2, "assistant-scoped compact_at_pct override must trigger compaction");

        // Executor node: turn 2 sees 80/100 (80%) < 90% default -> does not compact.
        let executor_client = scoped(provider, store.clone(), task, executor);
        let (ex1, _, _) = Turn::new(Uuid::new_v4(), settings.clone(), limits)
            .complete(executor_client.complete(make_req("turn 1")))
            .await;
        ex1.unwrap();
        let (ex2, _, compacted_exec) = Turn::new(Uuid::new_v4(), settings, limits)
            .complete(executor_client.complete(make_req("turn 2")))
            .await;
        ex2.unwrap();
        assert!(!compacted_exec, "executor without override must stay at 90% threshold");

        let recorded_roles: Vec<String> = sqlx::query_scalar(
            "SELECT role FROM model_behavior_events WHERE task_id = ? AND kind = 'compaction'",
        )
        .bind(task.to_string())
        .fetch_all(&store.pool)
        .await
        .unwrap();
        assert_eq!(recorded_roles, vec!["assistant".to_owned()]);
    }
}
