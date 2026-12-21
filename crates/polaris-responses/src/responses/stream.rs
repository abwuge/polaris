//! The two transports share a single event decoder. A tool is committed once,
//! even if the provider repeats the item in the final snapshot.
use super::{
    repetition::{runaway_tail, Watch},
    response_error, ErrorMapper,
};
use crate::{responses_usage, LlmError, LlmResponse, TokenUsage, TransientKind};
use polaris_plugin_sdk::llm::{stream_event, FunctionCall, StreamEvent};
use serde_json::{json, Value};

/// Maximum bytes accumulated for a single SSE event's `data:` payload.
pub(crate) const MAX_SSE_EVENT_BYTES: usize = 16 * 1024 * 1024;
const SHRINK_BUFFER_THRESHOLD: usize = 64 * 1024;

#[derive(Default)]
pub(crate) struct ResponseStream<'a> {
    error_mapper: ErrorMapper,
    repetition: crate::RepetitionPolicy,
    tools: &'a [Value],
    input: &'a [Value],
    data: String,
    max_event_bytes: usize,
    text: String,
    usage: TokenUsage,
    completed: bool,
    refused: bool,
    salvaged: bool,
    output: Vec<Value>,
    reasoning: bool,
    text_watch: Watch,
    reasoning_watch: Watch,
    argument_watch: Watch,
    item_id: Option<String>,
    call_index: Option<u64>,
    call: Option<FunctionCall>,
    arguments: String,
    confirmed: bool,
}

impl<'a> ResponseStream<'a> {
    pub(crate) fn new(
        error_mapper: ErrorMapper,
        parameters: &'a Value,
        input: &'a [Value],
        repetition: crate::RepetitionPolicy,
    ) -> Self {
        Self {
            error_mapper,
            repetition,
            tools: parameters["tools"].as_array().map_or(&[], Vec::as_slice),
            input,
            max_event_bytes: MAX_SSE_EVENT_BYTES,
            ..Self::default()
        }
    }

    #[cfg(test)]
    pub(crate) fn with_max_event_bytes(mut self, max_event_bytes: usize) -> Self {
        self.max_event_bytes = max_event_bytes;
        self
    }

    fn clear_data(&mut self) {
        self.data.clear();
        if self.data.capacity() > SHRINK_BUFFER_THRESHOLD {
            self.data.shrink_to(SHRINK_BUFFER_THRESHOLD);
        }
    }

    /// Only a complete SSE event resets the idle timer, never a partial line.
    pub(super) fn line(&mut self, line: &str) -> Result<bool, LlmError> {
        if line.is_empty() {
            if self.data.is_empty() {
                return Ok(false);
            }
            if self.data.trim() == "[DONE]" {
                self.clear_data();
                return Ok(false);
            }
            let event = serde_json::from_str(&self.data);
            self.clear_data();
            let event = event.map_err(|e| LlmError::Parse(e.to_string()))?;
            self.event(&event)?;
            return Ok(true);
        } else if let Some(data) = line.strip_prefix("data:") {
            let trimmed = data.trim_start();
            let limit = if self.max_event_bytes == 0 {
                MAX_SSE_EVENT_BYTES
            } else {
                self.max_event_bytes
            };
            let extra = trimmed.len().saturating_add(usize::from(!self.data.is_empty()));
            if self.data.len().saturating_add(extra) > limit {
                self.clear_data();
                return Err(LlmError::Parse(format!(
                    "SSE 单事件数据超出上限（>{limit} 字节）"
                )));
            }
            if !self.data.is_empty() {
                self.data.push('\n');
            }
            self.data.push_str(trimmed);
        }
        Ok(false)
    }

    pub(crate) fn event(&mut self, event: &Value) -> Result<(), LlmError> {
        match self.apply(event) {
            Err(LlmError::Repetition) => self.salvage(),
            Err(_) if self.confirmed => Err(LlmError::ToolStreamInterrupted {
                usage: terminal_usage(&event["response"]),
            }),
            result => result,
        }
    }

    fn apply(&mut self, event: &Value) -> Result<(), LlmError> {
        let kind = event["type"].as_str().unwrap_or_default();
        let item = &event["item"];
        let response = &event["response"];
        self.refused |= kind.starts_with("response.refusal.")
            || event["part"]["type"] == "refusal"
            || refusal_item(item);
        if matches!(kind, "response.completed" | "response.incomplete" | "response.failed") {
            self.refused |= response["incomplete_details"]["reason"] == "content_filter"
                || response["output"]
                    .as_array()
                    .is_some_and(|items| items.iter().any(refusal_item));
        }
        if self.refused {
            // Drain refusal framing for terminal usage. A later disconnect,
            // error or stray tool must never turn a refusal into a repair.
            if kind.starts_with("response.refusal.") || kind.starts_with("response.content_part.")
                || (kind.starts_with("response.output_item.") && item["type"] == "message")
            {
                return Ok(());
            }
            return Err(LlmError::Refused { usage: terminal_usage(response) });
        }
        if item["type"] == "function_call" || kind.starts_with("response.function_call_arguments.")
        {
            if let Some(index) = event["output_index"].as_u64() {
                if *self.call_index.get_or_insert(index) != index {
                    return Err(invalid_call());
                }
            }
            if let Some(call) = &self.call {
                if event.get("name").is_some_and(|n| n != &call.name)
                    || event.get("call_id").is_some_and(|id| id != &call.call_id)
                {
                    return Err(invalid_call());
                }
            }
        }
        if !self.reasoning
            && (kind.starts_with("response.reasoning") || item["type"] == "reasoning")
        {
            self.reasoning = true;
            stream_event(StreamEvent::Reasoning);
        }
        match kind {
            "response.reasoning_summary_text.delta" | "response.reasoning_text.delta" => {
                if self.reasoning_watch.repeated(
                    event["delta"].as_str().unwrap_or_default(),
                    false,
                    &self.repetition,
                ) {
                    return Err(LlmError::Repetition);
                }
            }
            "response.reasoning_summary_text.done" | "response.reasoning_text.done" => {
                self.reasoning_watch = Watch::default();
            }
            "response.output_text.delta" => {
                self.text_delta(
                    event["delta"]
                        .as_str()
                        .ok_or_else(|| LlmError::Parse("text delta 缺失".into()))?,
                )?;
            }
            "response.output_item.added" if item["type"] == "function_call" => {
                self.identify(item)?;
                if let Some(args) = item["arguments"].as_str() {
                    self.append(args)?;
                }
            }
            "response.function_call_arguments.delta" => {
                self.check_item_id(&event["item_id"])?;
                self.append(event["delta"].as_str().ok_or_else(invalid_call)?)?;
            }
            "response.function_call_arguments.done" => {
                self.check_item_id(&event["item_id"])?;
                self.snapshot(event["arguments"].as_str().ok_or_else(invalid_call)?)?;
            }
            "response.output_item.done" => {
                let already_confirmed = self.confirmed;
                self.item_done(item)?;
                if !already_confirmed && self.confirmed {
                    stream_event(StreamEvent::ToolDone(self.call.clone().unwrap()));
                }
            }
            "response.completed" => {
                if response.get("status").is_some_and(|s| s != "completed") {
                    return Err(LlmError::Parse("模型响应未完成".into()));
                }
                self.usage = responses_usage(&response["usage"]);
                // Some providers only send the final snapshot. If present,
                // validate its call against any item already dispatched.
                if let Some(items) = response["output"].as_array().filter(|v| !v.is_empty()) {
                    let count = items
                        .iter()
                        .filter(|i| i["type"] == "function_call")
                        .count();
                    if count > 1 {
                        // A final snapshot alone has not triggered ToolDone.
                        // Never repair a changed, duplicated or dispatched ID.
                        if self.call.is_none()
                            && self.arguments.is_empty()
                            && self.independent_calls(items)
                        {
                            return Err(LlmError::Incomplete {
                                usage: terminal_usage(response),
                            });
                        }
                        return Err(invalid_call());
                    }
                    if count == 0 && self.call.is_some() {
                        return Err(invalid_call());
                    }
                    self.output.clear();
                    for item in items {
                        self.item_done(item)?;
                    }
                }
                if !self.confirmed && (self.call.is_some() || !self.arguments.is_empty()) {
                    return Err(invalid_call());
                }
                let final_text = self
                    .output
                    .iter()
                    .filter(|item| item["type"] == "message")
                    .filter_map(|item| item["content"].as_array())
                    .flatten()
                    .filter(|part| part["type"] == "output_text")
                    .filter_map(|part| part["text"].as_str())
                    .collect::<String>();
                if !final_text.is_empty() && final_text != self.text {
                    if self.text.is_empty() {
                        self.text_delta(&final_text)?;
                    } else {
                        if Watch::default().repeated(&final_text, false, &self.repetition) {
                            return Err(LlmError::Repetition);
                        }
                        self.text = final_text;
                    }
                }
                if !self.confirmed
                    && self.text.trim().is_empty()
                    && response["output"]
                        .as_array()
                        .is_some_and(|items| items.iter().all(empty_text_item))
                {
                    return Err(LlmError::Incomplete {
                        usage: terminal_usage(response),
                    });
                }
                self.completed = true;
            }
            "response.failed" => return Err(response_error(&response["error"], self.error_mapper)),
            "error" => {
                return Err(response_error(
                    event.get("error").unwrap_or(event),
                    self.error_mapper,
                ))
            }
            "response.incomplete" => {
                let reason = &response["incomplete_details"]["reason"];
                if !reason.is_null() && reason != "max_output_tokens" {
                    return Err(LlmError::Provider("模型服务提前结束了回复。".into()));
                }
                return Err(LlmError::Incomplete {
                    usage: terminal_usage(response),
                });
            }
            _ => {}
        }
        Ok(())
    }

    fn text_delta(&mut self, text: &str) -> Result<(), LlmError> {
        if self.text_watch.repeated(text, false, &self.repetition) {
            return Err(LlmError::Repetition);
        }
        self.text.push_str(text);
        stream_event(StreamEvent::Text(text.to_owned()));
        Ok(())
    }

    fn check_item_id(&mut self, id: &Value) -> Result<(), LlmError> {
        if let Some(id) = id.as_str() {
            if self.item_id.get_or_insert_with(|| id.to_owned()) != id {
                return Err(invalid_call());
            }
        }
        Ok(())
    }

    fn independent_calls(&self, items: &[Value]) -> bool {
        let mut ids = std::collections::HashSet::new();
        items
            .iter()
            .filter(|item| item["type"] == "function_call")
            .all(|item| {
                let Some(id) = item["call_id"].as_str() else {
                    return false;
                };
                ids.insert(id)
                    && self.valid_call(id, item["name"].as_str().unwrap_or_default())
                    && item.get("status").is_none_or(|s| s == "completed")
                    && item["arguments"].as_str().is_some_and(|args| {
                        matches!(serde_json::from_str::<Value>(args), Ok(Value::Object(_)))
                    })
            })
    }

    fn valid_call(&self, id: &str, name: &str) -> bool {
        !id.is_empty()
            && !id.chars().any(|c| c.is_whitespace() || c.is_control())
            && !name.trim().is_empty()
            && self
                .tools
                .iter()
                .any(|tool| tool["type"] == "function" && tool["name"] == name)
            && !self.input.iter().any(|prior| prior["call_id"] == id)
    }

    fn identify(&mut self, item: &Value) -> Result<(), LlmError> {
        self.check_item_id(&item["id"])?;
        let name = item["name"].as_str().ok_or_else(invalid_call)?;
        let id = item["call_id"].as_str().ok_or_else(invalid_call)?;
        if let Some(call) = &self.call {
            if call.name != name || call.call_id != id {
                return Err(invalid_call());
            }
        } else {
            if !self.valid_call(id, name) {
                return Err(invalid_call());
            }
            self.call = Some(FunctionCall {
                name: name.to_owned(),
                call_id: id.to_owned(),
                arguments: String::new(),
            });
            stream_event(StreamEvent::ToolStarted(name.to_owned()));
        }
        Ok(())
    }

    fn append(&mut self, delta: &str) -> Result<(), LlmError> {
        if self.confirmed {
            return Err(invalid_call());
        }
        self.arguments.push_str(delta);
        if self.argument_watch.repeated(delta, true, &self.repetition) {
            return Err(LlmError::Repetition);
        }
        if !delta.is_empty() {
            stream_event(StreamEvent::ToolDelta(delta.to_owned()));
        }
        Ok(())
    }

    fn snapshot(&mut self, arguments: &str) -> Result<(), LlmError> {
        let remaining = arguments
            .strip_prefix(&self.arguments)
            .ok_or_else(invalid_call)?;
        if !remaining.is_empty() {
            self.append(remaining)?;
        }
        Ok(())
    }

    fn item_done(&mut self, item: &Value) -> Result<(), LlmError> {
        if item["type"] == "function_call" {
            if item.get("status").is_some_and(|s| s != "completed") {
                return Err(invalid_call());
            }
            self.identify(item)?;
            let args = item["arguments"].as_str().ok_or_else(invalid_call)?;
            if self.confirmed {
                if self.call.as_ref().unwrap().arguments != args {
                    return Err(invalid_call());
                }
                if self.output.iter().any(|i| i["type"] == "function_call") {
                    return Ok(());
                }
            } else {
                self.snapshot(args)?;
                if !matches!(serde_json::from_str::<Value>(args), Ok(Value::Object(_))) {
                    return Err(invalid_call());
                }
                self.confirm();
            }
        } else if item["type"] != "message" && !item["encrypted_content"].is_string() {
            return Ok(());
        }
        let mut item = item.clone();
        // Unstored item IDs are not portable across sockets. The call ID is.
        item.as_object_mut().unwrap().remove("id");
        self.output.push(item);
        Ok(())
    }

    fn confirm(&mut self) {
        let call = self.call.as_mut().unwrap();
        call.arguments = std::mem::take(&mut self.arguments);
        self.confirmed = true;
    }

    // Never retry a request whose action could already have started. A complete
    // JSON prefix without item.done is usable only for a detected runaway tail.
    pub(crate) fn disconnected(&mut self, error: LlmError) -> Result<(), LlmError> {
        if self.refused {
            return Err(LlmError::Refused { usage: None });
        }
        if !self.confirmed {
            return Err(error);
        }
        self.salvage()
    }

    fn salvage(&mut self) -> Result<(), LlmError> {
        if !self.confirmed {
            self.call.as_ref().ok_or(LlmError::Repetition)?;
            let mut objects =
                serde_json::Deserializer::from_str(&self.arguments).into_iter::<Value>();
            if !matches!(objects.next(), Some(Ok(Value::Object(_)))) {
                return Err(LlmError::Repetition);
            }
            let end = objects.byte_offset();
            let (prefix, tail) = self.arguments.split_at(end);
            if !runaway_tail(tail, &self.repetition)
                || Watch::default().repeated(prefix, true, &self.repetition)
            {
                return Err(LlmError::Repetition);
            }
            self.arguments.truncate(end);
            self.confirm();
        }
        let call = self.call.as_ref().unwrap();
        self.output
            .retain(|i| i["type"] == "reasoning" && i["encrypted_content"].is_string());
        self.output.push(
            json!({"type":"function_call","name":call.name,"call_id":call.call_id,
            "arguments":call.arguments,"status":"completed"}),
        );
        self.text.clear();
        self.completed = true;
        self.salvaged = true;
        Ok(())
    }

    pub(crate) fn completed(&self) -> bool {
        self.completed
    }

    pub(crate) fn salvaged(&self) -> bool {
        self.salvaged
    }

    pub(crate) fn take_output(&mut self) -> Vec<Value> {
        std::mem::take(&mut self.output)
    }

    pub(crate) fn finish(mut self) -> Result<LlmResponse, LlmError> {
        if !self.completed {
            self.disconnected(LlmError::transient(TransientKind::InterruptedStream))?;
        }
        if self.text.trim().is_empty() && !self.confirmed {
            return Err(LlmError::Parse("模型未返回文本或工具调用".into()));
        }
        Ok(LlmResponse {
            tool_calls: self.call.into_iter().collect(),
            replay: None,
            text: self.text,
            usage: self.usage,
        })
    }
}

fn terminal_usage(response: &Value) -> Option<TokenUsage> {
    let usage = &response["usage"];
    for field in ["input_tokens", "output_tokens"] {
        u32::try_from(usage[field].as_u64()?).ok()?;
    }
    Some(responses_usage(usage))
}

fn refusal_item(item: &Value) -> bool {
    item["type"] == "refusal"
        || (item["type"] == "message"
            && item["content"]
                .as_array()
                .is_some_and(|parts| parts.iter().any(|part| part["type"] == "refusal")))
}

fn empty_text_item(item: &Value) -> bool {
    item["type"] == "reasoning"
        || (item["type"] == "message"
            && item["content"].as_array().is_some_and(|parts| {
                parts.iter().all(|part| {
                    part["type"] == "output_text"
                        && part["text"].as_str().is_some_and(|s| s.trim().is_empty())
                })
            }))
}

fn invalid_call() -> LlmError {
    LlmError::Provider("模型返回的工具调用不完整、重复或不一致，已停止执行。".into())
}
