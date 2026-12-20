mod repetition;
mod stream;

use super::{transport_error, LlmError, LlmRequest, LlmResponse, TransientKind};
use futures_util::StreamExt;
use polaris_plugin_sdk::llm::ReplayHistory;
pub(crate) use stream::ResponseStream;
use serde_json::{json, Value};
use tokio::time::{timeout_at, Instant};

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
    let mut body = json!({"model": request.model.id, "reasoning": {"effort": request.model.effort}});
    body["input"] = Value::Array(history.input);
    for key in ["tools", "tool_choice", "parallel_tool_calls"] {
        if let Some(param) = history.parameters.get(key) {
            body[key] = param.clone();
        }
    }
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
    http: &super::Transport,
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
    http: &super::Transport,
    endpoint: &str,
    token: Option<&str>,
    mut history: ReplayHistory,
    has_images: bool,
    error_mapper: ErrorMapper,
) -> Result<LlmResponse, LlmError> {
    // A redirected or transparently retried POST can be an additional paid
    // generation. Only the runtime can reserve a second bounded attempt.
    let (idle, repetition) = (http.idle, http.repetition);
    let http = if polaris_plugin_sdk::llm::SINGLE_ACCOUNTED_SEND.try_with(|_| ()).is_ok() {
        http.single_attempt(endpoint)
    } else { http.regular(endpoint) };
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
    let mut result = ResponseStream::new(
        error_mapper, &history.parameters, body["input"].as_array().unwrap(), repetition,
    );
    let mut deadline = Instant::now() + idle;
    loop {
        let bytes = match timeout_at(deadline, stream.next()).await {
            Ok(Some(Ok(bytes))) => bytes,
            Ok(None) => break,
            Ok(Some(Err(error))) => {
                result.disconnected(transport_error::reqwest(error))?;
                break;
            }
            Err(_) => {
                result.disconnected(LlmError::transient(TransientKind::Timeout))?;
                break;
            }
        };
        if feed_sse(&mut result, &mut buffer, &bytes)? {
            deadline = Instant::now() + idle;
        }
        if result.completed() {
            break;
        }
    }
    if !result.completed() && !buffer.is_empty() {
        let line = String::from_utf8(buffer).map_err(|e| LlmError::Parse(e.to_string()))?;
        result.line(line.trim_end_matches(['\r', '\n']))?;
    }
    if !result.completed() { result.line("")?; }
    if !result.completed() {
        result.disconnected(LlmError::transient(TransientKind::InterruptedStream))?;
    }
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

/// Scan each network fragment once. Complete lines borrow the network buffer,
/// and only a line spanning fragments needs a copy. UTF-8 may split anywhere.
fn feed_sse(
    stream: &mut ResponseStream<'_>,
    pending: &mut Vec<u8>,
    chunk: &[u8],
) -> Result<bool, LlmError> {
    let mut progress = false;
    for part in chunk.split_inclusive(|&b| b == b'\n') {
        if !part.ends_with(b"\n") {
            pending.extend_from_slice(part);
            break;
        }
        let line = if pending.is_empty() {
            part
        } else {
            pending.extend_from_slice(part);
            pending.as_slice()
        };
        let line = std::str::from_utf8(line).map_err(|error| LlmError::Parse(error.to_string()))?;
        progress |= stream.line(line.trim_end_matches(['\r', '\n']))?;
        pending.clear();
        if stream.completed() {
            break;
        }
    }
    Ok(progress)
}

/// Resume directly from the original native window with the caller's additions.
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
    let mut body = json!({
        "model": request.model.id, "reasoning": {"effort": request.model.effort},
        "store": false, "stream": true
    });
    if !request.tools.is_empty() {
        body["tools"] = Value::Array(request.tools.clone());
        body["tool_choice"] = json!("auto");
        body["parallel_tool_calls"] = json!(false);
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

#[cfg(test)]
mod tests {
    use super::*;
    fn event(stream: &mut ResponseStream, data: Value) -> Result<(), LlmError> {
        stream.line(&format!("data: {data}"))?;
        stream.line("").map(drop)
    }
    #[test]
    fn sse_decodes_any_fragment_boundary_and_stops_at_completion() {
        let wire = concat!(
            ": heartbeat\r\n\r\n",
            "data: {\"type\":\"response.output_text.delta\",\r\n",
            "data: \"delta\":\"完成 🪐\"}\r\n\r\n",
            "data: {\"type\":\"response.completed\",\"response\":{\"usage\":{\"input_tokens\":3,\"output_tokens\":4}}}\n\n",
            "data: invalid-after-completion\n\n",
        ).as_bytes();
        for width in 1..=wire.len() {
            let mut stream = ResponseStream::default();
            let mut pending = Vec::new();
            let mut progress = false;
            for chunk in wire.chunks(width) {
                progress |= feed_sse(&mut stream, &mut pending, chunk).unwrap();
                if stream.completed() { break; }
            }
            assert!(pending.is_empty() && progress);
            let result = stream.finish().unwrap();
            assert_eq!(result.text, "完成 🪐");
            assert_eq!(result.usage.total(), 7);
        }
    }

    #[test]
    fn sse_partial_lines_and_heartbeats_do_not_extend_the_deadline() {
        let mut stream = ResponseStream::default();
        let mut pending = Vec::new();
        for part in [b": ping\n\n".as_slice(), b"data: {\"type\":", b"\"response.in_progress\"}\r\n"] {
            assert!(!feed_sse(&mut stream, &mut pending, part).unwrap());
        }
        assert!(feed_sse(&mut stream, &mut pending, b"\n").unwrap());
        assert!(matches!(feed_sse(&mut stream, &mut pending, b"data: \xff\n"), Err(LlmError::Parse(_))));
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
        let http = crate::Transport::default();
        let result = complete(&http, &endpoint, None, "fixture", LlmRequest { tools: vec![], replay: None,
            model: "gpt-test".into(), system: None, messages: vec![],
            temperature: None, max_tokens: None, context_items: vec![], prompt_cache_key: None,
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

#[cfg(test)]
mod stream_tests;
