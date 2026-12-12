//! A completed function item may start an operation while the provider is still
//! reporting usage. Both futures belong to the caller, so cancellation drops
//! the model stream and the operation together.
use super::*;
use crate::llm::{FunctionCall, LlmResponse, StreamEvent, StreamSink, STREAM_SINK};
use futures_util::future::BoxFuture;
use std::sync::Mutex;
use std::time::{Duration, Instant};
use tokio::sync::mpsc;

type Completion = (std::result::Result<LlmResponse, LlmError>, TokenUsage, bool);
type Inference = BoxFuture<'static, Completion>;
type Target = (
    Arc<crate::Store>,
    polaris_core::TaskId,
    polaris_core::AgentId,
);

pub(super) struct Pending {
    // Polled exclusively by execute_step. The mutex keeps Executor Sync
    // without spawning a detached request that could outlive its caller.
    future: Mutex<Inference>,
    call: FunctionCall,
    context: crate::llm::capacity::ObservedContext,
}

struct Preview {
    target: Option<Target>,
    secrets: Option<Vec<String>>,
    text: String,
    last: Option<Instant>,
}

fn preview_text(text: &str, secrets: Option<&[String]>) -> String {
    let redacted = crate::secrets::redact_with_secrets(text, secrets);
    // Redact complete matches first, then withhold any unfinished credential
    // at the edge of the latest chunk, including overlapping prefixes.
    let mut end = redacted.len();
    for secret in secrets.into_iter().flatten().filter(|s| !s.is_empty()) {
        let mut start = redacted.len().saturating_sub(secret.len());
        while !redacted.is_char_boundary(start) {
            start += 1;
        }
        if let Some((i, _)) = redacted[start..]
            .char_indices()
            .find(|(i, _)| secret.starts_with(&redacted[start + i..]))
        {
            end = end.min(start + i);
        }
    }
    let mut start = end.saturating_sub(16384);
    while !redacted.is_char_boundary(start) {
        start += 1;
    }
    redacted[start..end].to_owned()
}

impl Preview {
    fn send(&mut self, status: String, partial: bool) {
        let Some((store, task, agent)) = &self.target else {
            return;
        };
        if partial
            && self
                .last
                .is_some_and(|last| last.elapsed() < Duration::from_millis(60))
        {
            return;
        }
        let visible = if self.text.is_empty() {
            String::new()
        } else {
            preview_text(&self.text, self.secrets.as_deref())
        };
        store.generation_progress(*task, *agent, status, visible);
        self.last = partial.then(Instant::now);
    }

    fn event(&mut self, event: StreamEvent) {
        match event {
            StreamEvent::Reasoning => self.send("正在思考".into(), false),
            StreamEvent::Text(delta) => {
                self.text.push_str(&delta);
                self.send("正在生成回复".into(), true);
            }
            StreamEvent::ToolStarted(name) => self.send(format!("正在准备工具 {name}"), false),
            StreamEvent::ToolDone(call) => {
                self.send(format!("正在处理工具调用 {}", call.name), false)
            }
            StreamEvent::Retry(status) => {
                self.text.clear();
                self.send(status, false);
            }
        }
    }
}

impl Drop for Preview {
    fn drop(&mut self) {
        if let Some((store, task, agent)) = &self.target {
            store.generation_progress(*task, *agent, String::new(), String::new());
        }
    }
}

impl Executor {
    pub(super) async fn infer(
        &mut self,
        frame: crate::acquisition::Frame,
        lookup: Option<MemoryLookup>,
        id: uuid::Uuid,
        request: LlmRequest,
        tools: &[serde_json::Value],
        waiting: bool,
    ) -> std::result::Result<LlmResponse, LlmError> {
        let context = crate::llm::capacity::ObservedContext {
            model: self.model.id.clone(),
            system_hash: crate::util::hash(request.system.as_deref().unwrap_or_default()),
            base_bytes: crate::llm::capacity::ObservedContext::base_bytes(&request),
            ..Default::default()
        };
        let settings = self.context.clone();
        let limits = self.model_limits;
        let client = self.client.clone();
        let infer = async move {
            crate::acquisition::FRAME
                .scope(
                    frame,
                    REQUESTED_MEMORY.scope(
                        lookup,
                        crate::llm::durable::complete_window(
                            &settings,
                            limits,
                            id,
                            client.complete(request),
                        ),
                    ),
                )
                .await
        };
        if tools.is_empty() {
            return self.finish_inference(infer.await, context);
        }

        let secrets = match &self.durable {
            Some((store, ..)) => store.cached_secrets().await,
            None => None,
        };
        let mut preview = Preview {
            target: self.durable.clone(),
            secrets,
            text: String::new(),
            last: None,
        };
        preview.send("等待模型响应".into(), false);
        let preview = Mutex::new(preview);
        let (tx, mut rx) = mpsc::channel(1);
        let sink: StreamSink = Arc::new(move |event| {
            if let StreamEvent::ToolDone(call) = &event {
                let _ = tx.try_send(call.clone());
            }
            if let Ok(mut view) = preview.lock() {
                view.event(event);
            }
        });
        let mut future: Inference = Box::pin(STREAM_SINK.scope(sink, infer));
        let result = tokio::select! {
            biased;
            finished = &mut future => finished,
            Some(call) = rx.recv() => {
                // Linked replies are consumed directly by the waiting parent.
                // Invalid arguments also need the final receipt before repair.
                let linked = matches!(call.name.as_str(), "handoff" | "conversation_await_task")
                    || (waiting && matches!(call.name.as_str(), "done" | "deliver" | "blocked"));
                let dispatch = !linked && native::decision(&call, tools)
                        .and_then(|value| self.decode(&value.to_string(), waiting)).is_ok();
                if dispatch {
                    self.pending_stream = Some(Pending {future: Mutex::new(future), call:call.clone(), context});
                    return Ok(LlmResponse{tool_calls:vec![call], text:String::new(), usage:TokenUsage::default(),replay:None});
                }
                future.await
            }
        };
        self.finish_inference(result, context)
    }

    fn finish_inference(
        &mut self,
        (response, compaction, compacted): Completion,
        mut context: crate::llm::capacity::ObservedContext,
    ) -> std::result::Result<LlmResponse, LlmError> {
        self.pending_usage.add(compaction);
        self.context_changed |= compacted;
        if let Ok(response) = &response {
            context.input_tokens = response.usage.input_tokens;
            context.output_tokens = response.usage.output_tokens;
            self.state.observed_context = Some(context);
        }
        response
    }

    pub(super) async fn run_operation(
        &mut self,
        step: &ExecutorStep,
        conversations: Option<&ConversationAccess<'_>>,
    ) -> Result<(String, StepEvent, bool)> {
        let Some(pending) = self.pending_stream.take() else {
            return self.apply_step(step, conversations).await;
        };
        let future = pending.future.into_inner().expect("unshared stream");
        let (result, end) = tokio::join!(self.apply_step(step, conversations), future);
        let response = self.finish_inference(end, pending.context)?;
        self.pending_usage.add(response.usage);
        if response.tool_calls.as_slice() != [pending.call] {
            return Err(LlmError::Provider(
                "工具调用在执行后发生变化，已停止，未重新执行。".into(),
            )
            .into());
        }
        result
    }
}

#[cfg(test)]
mod tests;
