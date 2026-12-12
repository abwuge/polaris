use super::{transport_error, LlmError, LlmRequest, LlmResponse, TokenUsage, TransientKind};
use polaris_plugin_sdk::llm::ReplayHistory;
use futures_util::StreamExt;
use serde_json::{json, Value};

/// Optional provider-specific classification, before generic transport handling.
pub type ErrorMapper = Option<fn(&Value) -> Option<LlmError>>;

/// Count the same effective replay items that a Responses generation would
/// send. The counter describes input, whereas inference can add generation
/// framing. Budget the serialized non-input parameter envelope separately,
/// using a byte allowance instead of a fitted token-count multiplier.
pub async fn input_token_bound(
    http: &reqwest::Client, endpoint: &str, token: Option<&str>, scope: &str, request: &LlmRequest,
) -> Option<u64> {
    let (history, _) = prepare_replay(endpoint, scope, request.clone()).ok()?;
    let mut body = json!({"model":request.model.0});
    body["input"] = Value::Array(history.input);
    if let Some(reasoning) = history.parameters.get("reasoning") { body["reasoning"] = reasoning.clone(); }
    let mut outbound = http.post(format!("{}/responses/input_tokens", endpoint.trim_end_matches('/'))).json(&body);
    if let Some(token) = token { outbound = outbound.bearer_auth(token); }
    let response = outbound.send().await.ok()?.error_for_status().ok()?.json::<Value>().await.ok()?;
    if response["object"] != "response.input_tokens" { return None; }
    let count = response["input_tokens"].as_u64()?;
    // The completion cap itself is added only after admission. Reserve enough
    // bytes for its largest representable wire form, including the field name.
    let mut envelope = history.parameters;
    envelope["max_output_tokens"] = u32::MAX.into();
    Some(count.saturating_add(serde_json::to_vec(&envelope).ok()?.len() as u64))
}

pub async fn complete(
    http: &reqwest::Client,
    endpoint: &str,
    token: Option<&str>,
    scope: &str,
    request: LlmRequest,
    error_mapper: ErrorMapper,
) -> Result<LlmResponse, LlmError> {
    let has_images = request.has_images();
    let (history, _) = prepare_replay(endpoint, scope, request)?;
    send_http(http, endpoint, token, history, has_images, error_mapper).await
}

pub(crate) async fn send_http(
    http: &reqwest::Client,
    endpoint: &str,
    token: Option<&str>,
    mut history: ReplayHistory,
    has_images: bool,
    error_mapper: ErrorMapper,
) -> Result<LlmResponse, LlmError> {
    // A redirected or transparently retried POST can be an additional paid
    // generation. Only the runtime can reserve a second bounded attempt.
    let http = if polaris_plugin_sdk::llm::SINGLE_ACCOUNTED_SEND.try_with(|_| ()).is_ok() {
        super::single_attempt_http()
    } else { http };
    let mut body = history.parameters.clone();
    body["input"] = Value::Array(history.input);
    let mut outbound = http
        .post(format!("{}/responses", endpoint.trim_end_matches('/')))
        .json(&body);
    if let Some(token) = token {
        outbound = outbound.bearer_auth(token);
    }
    let response = outbound.send().await.map_err(transport_error::reqwest)?;
    if !response.status().is_success() {
        let status = response.status();
        let retry_after = transport_error::retry_after(response.headers());
        let body = response.text().await.unwrap_or_default();
        let error = serde_json::from_str::<Value>(&body).unwrap_or_default();
        if let Some(error) = error_mapper.and_then(|map| map(error.get("error").unwrap_or(&error))) {
            return Err(error);
        }
        if let Some(error) = transport_error::http(status.as_u16(), &body, retry_after) {
            return Err(error);
        }
        let detail = super::http_error(status.as_u16());
        return Err(LlmError::Provider(
            if has_images && (status.as_u16() == 400 || status.as_u16() == 422) {
                format!("{detail}；请确认当前模型及连接支持图片输入，或移除图片后重试")
            } else { detail },
        ));
    }
    let mut stream = response.bytes_stream();
    let mut buffer = Vec::new();
    let mut result = ResponseStream::new(error_mapper);
    while let Some(bytes) = stream.next().await {
        buffer.extend_from_slice(&bytes.map_err(transport_error::reqwest)?);
        while let Some(end) = buffer.iter().position(|b| *b == b'\n') {
            let line = String::from_utf8(buffer.drain(..=end).collect())
                .map_err(|e| LlmError::Parse(e.to_string()))?;
            result.line(line.trim_end_matches(['\r', '\n']))?;
        }
    }
    if !buffer.is_empty() {
        let line = String::from_utf8(buffer).map_err(|e| LlmError::Parse(e.to_string()))?;
        result.line(line.trim_end_matches(['\r', '\n']))?;
    }
    result.line("")?;
    let output = result.take_output();
    let mut response = result.finish()?;
    if history.parameters.get("prompt_cache_key").is_some() {
        let Value::Array(input) = body["input"].take() else { unreachable!() };
        history.input = input;
        history.input.extend(output);
        response.replay = Some(history);
    }
    Ok(response)
}

/// Resume directly from the original native window. The caller supplies
/// additions, not a transcript to compare with or reconstruct.
pub(crate) fn prepare_replay(endpoint: &str, scope: &str, request: LlmRequest) -> Result<(ReplayHistory, Option<usize>), LlmError> {
    let scope = format!("{}:{}", endpoint.trim_end_matches('/'), scope);
    let mut parameters = parameters(&request);
    if request.prompt_cache_key.is_some() {
        parameters["include"] = json!(["reasoning.encrypted_content"]);
    }
    let added = request.response_input();
    let (mut input, appended_at) = match request.replay {
        Some(previous) => {
            if previous.scope != scope
                || previous.parameters["model"] != parameters["model"]
                || previous.parameters["prompt_cache_key"] != parameters["prompt_cache_key"]
                || previous.sent_len > previous.input.len() {
                return Err(LlmError::Provider("原生上下文所属模型、连接或缓存键不匹配".into()));
            }
            let start = (previous.parameters == parameters).then_some(previous.input.len());
            (previous.input, start)
        }
        None => (Vec::new(), None),
    };
    input.extend(added);
    let sent_len = input.len();
    Ok((ReplayHistory { scope, parameters, input, sent_len }, appended_at))
}
pub(crate) fn parameters(request: &LlmRequest) -> Value {
    let mut body = json!({"model":request.model.0,"store":false,"stream":true});
    if let Some(effort) = &request.reasoning_effort {
        body["reasoning"] = json!({"effort": effort});
    }
    if let Some(cache_key) = &request.prompt_cache_key {
        body["prompt_cache_key"] = cache_key.clone().into();
    }
    if let Some(max) = request.max_tokens {
        body["max_output_tokens"] = max.into();
    }
    if let Some(temperature) = request.temperature {
        body["temperature"] = temperature.into();
    }
    body
}

fn response_error(error: &Value, mapper: ErrorMapper) -> LlmError {
    if let Some(error) = mapper.and_then(|map| map(error)) { return error; }
    if super::context_length_error(&error.to_string()) {
        return LlmError::ContextLength;
    }
    if let Some(error) = transport_error::event(error) { return error; }
    let detail = error.to_string().to_ascii_lowercase();
    LlmError::Provider(if detail.contains("image") || detail.contains("vision") {
        "模型拒绝了图片输入；请选用支持视觉的模型或移除图片后重试".into()
    } else {
        "模型响应失败，请重试".into()
    })
}
#[derive(Default)]
pub(crate) struct ResponseStream {
    error_mapper: ErrorMapper,
    data: String,
    text: String,
    usage: TokenUsage,
    completed: bool,
    output: Vec<Value>,
}
impl ResponseStream {
    pub(crate) fn new(error_mapper: ErrorMapper) -> Self { Self { error_mapper, ..Self::default() } }
    fn line(&mut self, line: &str) -> Result<(), LlmError> {
        if line.is_empty() {
            if self.data.is_empty() {
                return Ok(());
            }
            let data = std::mem::take(&mut self.data);
            if data.trim() == "[DONE]" {
                return Ok(());
            }
            let event: Value =
                serde_json::from_str(&data).map_err(|e| LlmError::Parse(e.to_string()))?;
            self.event(&event)?;
        } else if let Some(data) = line.strip_prefix("data:") {
            if !self.data.is_empty() {
                self.data.push('\n');
            }
            self.data.push_str(data.trim_start());
        }
        Ok(())
    }
    pub(crate) fn event(&mut self, event: &Value) -> Result<(), LlmError> {
        match event["type"].as_str() {
            Some("response.output_text.delta") => self.text.push_str(
                event["delta"]
                    .as_str()
                    .ok_or_else(|| LlmError::Parse("text delta 缺失".into()))?,
            ),
            Some("response.output_item.done") => {
                if let Some(item) = replayable_item(&event["item"]) {
                    self.output.push(item);
                }
            }
            Some("response.completed") => {
                // A gateway can omit output_item.done; the completed response
                // is authoritative when it contains the complete output.
                if let Some(items) = event["response"]["output"].as_array() {
                    self.output = items.iter().filter_map(replayable_item).collect();
                }
                self.completed = true;
                self.usage = super::responses_usage(&event["response"]["usage"]);
            }
            Some("response.failed") => return Err(response_error(&event["response"]["error"], self.error_mapper)),
            Some("error") => return Err(response_error(event.get("error").unwrap_or(event), self.error_mapper)),
            Some("response.incomplete") => {
                return Err(LlmError::Incomplete { usage: event["response"]["usage"].as_object()
                    .filter(|u| u.get("input_tokens").is_some_and(|v|v.is_u64()) && u.get("output_tokens").is_some_and(|v|v.is_u64()))
                    .map(|_|super::responses_usage(&event["response"]["usage"])) })
            }
            _ => {}
        }
        Ok(())
    }

    pub(crate) fn take_output(&mut self) -> Vec<Value> {
        std::mem::take(&mut self.output)
    }

    pub(crate) fn finish(self) -> Result<LlmResponse, LlmError> {
        if !self.completed {
            return Err(LlmError::transient(TransientKind::InterruptedStream));
        }
        if self.text.trim().is_empty() {
            return Err(LlmError::Parse("模型未返回文本".into()));
        }
        Ok(LlmResponse { tool_calls: vec![], replay: None,
            text: self.text,
            usage: self.usage,
        })
    }
}
fn replayable_item(item: &Value) -> Option<Value> {
    let mut item = item.as_object()?.clone();
    if item.get("type").and_then(Value::as_str) != Some("message")
        && !item.get("encrypted_content").is_some_and(Value::is_string) {
        return None;
    }
    // Unstored provider IDs are not portable across sockets or processes.
    item.remove("id");
    Some(Value::Object(item))
}

#[cfg(test)]
mod tests {
    use super::*;
    fn event(stream: &mut ResponseStream, data: Value) -> Result<(), LlmError> {
        stream.line(&format!("data: {data}"))?;
        stream.line("")
    }
    #[tokio::test]
    async fn loopback_interrupted_responses_discard_partial_output() {
        use tokio::{io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader}, net::TcpListener};

        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let endpoint = format!("http://{}/v1", listener.local_addr().unwrap());
        let server = tokio::spawn(async move {
            let (socket, _) = listener.accept().await.unwrap();
            let mut socket = BufReader::new(socket);
            let mut line = String::new();
            socket.read_line(&mut line).await.unwrap();
            assert!(line.starts_with("POST /v1/responses "));
            let mut content_length = None;
            loop {
                line.clear();
                assert_ne!(socket.read_line(&mut line).await.unwrap(), 0);
                if line == "\r\n" { break; }
                if let Some(length) = line.to_ascii_lowercase().strip_prefix("content-length:") {
                    content_length = Some(length.trim().parse::<usize>().unwrap());
                }
            }
            socket.read_exact(&mut vec![0; content_length.unwrap()]).await.unwrap();
            let partial = "data: {\"type\":\"response.output_text.delta\",\"delta\":\"partial action\"}\n\n";
            // The socket closes before the promised body and terminal event arrive.
            socket.write_all(format!("HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{partial}", partial.len() + 100).as_bytes()).await.unwrap();
            socket.shutdown().await.unwrap();
        });
        let http = reqwest::Client::builder().no_proxy().timeout(std::time::Duration::from_secs(5)).build().unwrap();
        let result = complete(&http, &endpoint, None, "fixture", LlmRequest { tools: vec![], replay: None,
            model: "gpt-test".into(), system: None, messages: vec![],
            temperature: None, max_tokens: None, context_items: vec![], prompt_cache_key: None, reasoning_effort: None,
        }, None).await;
        server.await.unwrap();
        assert!(matches!(result, Err(LlmError::Transient { kind: TransientKind::InterruptedStream, .. })), "{result:?}");
    }

    #[test]
    fn interrupted_and_late_failure_are_not_success() {
        let mut stream = ResponseStream::default();
        event(
            &mut stream,
            json!({"type":"response.output_text.delta","delta":"部分结果"}),
        )
        .unwrap();
        assert!(stream.finish().is_err());
        let mut stream = ResponseStream::default();
        assert!(event(&mut stream,json!({"type":"response.failed","response":{"error":{"code":"invalid_request_error"}}})).is_err());
    }
    #[test]
    fn streamed_context_rejection_can_trigger_compression() {
        let mut stream = ResponseStream::default();
        assert!(matches!(
            event(
                &mut stream,
                json!({"type":"response.failed","response":{"error":{"code":"context_length_exceeded"}}})
            ),
            Err(LlmError::ContextLength)
        ));
    }
    #[test]
    fn completion_preserves_text_and_usage() {
        let mut stream = ResponseStream::default();
        event(
            &mut stream,
            json!({"type":"response.output_text.delta","delta":"完成"}),
        )
        .unwrap();
        event(&mut stream,json!({"type":"response.completed","response":{"usage":{"input_tokens":17,"output_tokens":3,"input_tokens_details":{"cached_tokens":0}}}})).unwrap();
        let result = stream.finish().unwrap();
        assert_eq!(result.text, "完成");
        assert_eq!(result.usage.total(), 20);
        assert_eq!(result.usage.cached_input_tokens, Some(0));
    }
    #[test]
    fn trailing_event_without_blank_line_and_done_sentinel_succeed() {
        let mut stream = ResponseStream::default();
        event(
            &mut stream,
            json!({"type":"response.output_text.delta","delta":"ok"}),
        )
        .unwrap();
        stream
            .line(r#"data: {"type":"response.completed","response":{"usage":{"input_tokens":5,"output_tokens":2}}}"#)
            .unwrap();
        stream.line("").unwrap();
        stream.line("data: [DONE]").unwrap();
        stream.line("").unwrap();
        let result = stream.finish().unwrap();
        assert_eq!(result.text, "ok");
        assert_eq!(result.usage.total(), 7);
    }
}
