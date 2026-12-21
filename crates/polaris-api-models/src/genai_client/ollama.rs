//! genai's native Ollama adapter ignores both reasoning_effort and extra_body.
//! Send the model's think setting through /api/chat and read its NDJSON stream.
use std::time::Duration;

use futures_util::StreamExt;
use polaris_plugin_sdk::plugin_io::RepetitionPolicy;
use polaris_responses::{
    read_bounded_error_body, transport_error, MAX_ERROR_BODY_BYTES,
};
use serde_json::{json, Value};
use tokio::time::{timeout_at, Instant};

use super::{
    finish_text, unexpected_tool, LlmError, LlmRequest, LlmResponse, Role, ServiceTarget,
    TextEnd, TextStreamGuard, TransientKind, MAX_STREAM_TEXT_BYTES,
};

pub(super) const MAX_NDJSON_LINE_BYTES: usize = 4 * 1024 * 1024;
const SHRINK_LINE_THRESHOLD: usize = 64 * 1024;

pub(super) async fn complete(
    http: &reqwest::Client,
    target: ServiceTarget,
    request: LlmRequest,
    idle: Duration,
    repetition: RepetitionPolicy,
) -> Result<LlmResponse, LlmError> {
    complete_with_limits(
        http,
        target,
        request,
        idle,
        repetition,
        MAX_NDJSON_LINE_BYTES,
        MAX_STREAM_TEXT_BYTES,
    )
    .await
}

async fn complete_with_limits(
    http: &reqwest::Client,
    target: ServiceTarget,
    request: LlmRequest,
    idle: Duration,
    repetition: RepetitionPolicy,
    max_line_bytes: usize,
    max_text_bytes: usize,
) -> Result<LlmResponse, LlmError> {
    let mut messages = Vec::new();
    if let Some(system) = request.system {
        messages.push(json!({"role":"system","content":system}));
    }
    for message in request.messages {
        let role = match message.role {
            Role::Developer => "system",
            Role::User => "user",
            Role::Assistant => "assistant",
        };
        let mut item = json!({"role":role,"content":message.content});
        if !message.images.is_empty() {
            item["images"] =
                Value::Array(message.images.into_iter().map(|i| i.data.into()).collect());
        }
        messages.push(item);
    }
    let mut body = json!({
        "model": request.model.id, "think": request.model.effort,
        "messages": messages, "stream": true,
    });
    if let Some(temperature) = request.temperature {
        body["options"]["temperature"] = temperature.into();
    }
    if let Some(max_tokens) = request.max_tokens {
        body["options"]["num_predict"] = max_tokens.into();
    }
    let endpoint = target.endpoint.base_url().trim_end_matches('/');
    let mut outbound = http.post(format!("{endpoint}/api/chat")).json(&body);
    if let Ok(token) = target.auth.single_key_value() {
        if !token.is_empty() {
            outbound = outbound.bearer_auth(token);
        }
    }
    let response = outbound.send().await.map_err(transport_error::reqwest)?;
    if !response.status().is_success() {
        let status = response.status().as_u16();
        let retry = transport_error::retry_after(response.headers());
        let body = read_bounded_error_body(response, MAX_ERROR_BODY_BYTES).await;
        return Err(transport_error::http(status, &body, retry)
            .unwrap_or_else(|| LlmError::Provider(polaris_responses::http_error(status))));
    }

    let mut stream = response.bytes_stream();
    let mut pending = Vec::new();
    let mut guard = TextStreamGuard::new(repetition, max_text_bytes);
    let mut deadline = Instant::now() + idle;

    loop {
        let chunk = match timeout_at(deadline, stream.next()).await {
            Ok(Some(Ok(bytes))) => bytes,
            Ok(None) => break,
            Ok(Some(Err(err))) => return Err(transport_error::reqwest(err)),
            Err(_) => return Err(LlmError::transient(TransientKind::Timeout)),
        };

        for part in chunk.split_inclusive(|&b| b == b'\n') {
            if pending.len().saturating_add(part.len()) > max_line_bytes {
                pending.clear();
                return Err(LlmError::Parse(format!(
                    "Ollama 单行响应超出上限（>{max_line_bytes} 字节）"
                )));
            }
            if !part.ends_with(b"\n") {
                pending.extend_from_slice(part);
                break;
            }
            let raw_line = if pending.is_empty() {
                part
            } else {
                pending.extend_from_slice(part);
                pending.as_slice()
            };
            let trimmed = trim_ascii_whitespace(raw_line);
            let outcome = if trimmed.is_empty() {
                Ok(LineOutcome::Blank)
            } else {
                process_ndjson_line(trimmed, &mut guard)
            };
            pending.clear();
            if pending.capacity() > SHRINK_LINE_THRESHOLD {
                pending.shrink_to(SHRINK_LINE_THRESHOLD);
            }
            match outcome? {
                LineOutcome::Blank => {}
                LineOutcome::Progress => deadline = Instant::now() + idle,
                LineOutcome::Finished(response) => return Ok(response),
            }
        }
    }

    let trailing = trim_ascii_whitespace(&pending);
    if !trailing.is_empty() {
        if let LineOutcome::Finished(response) = process_ndjson_line(trailing, &mut guard)? {
            return Ok(response);
        }
    }

    Err(LlmError::transient(TransientKind::InterruptedStream))
}

enum LineOutcome {
    Blank,
    Progress,
    Finished(LlmResponse),
}

fn trim_ascii_whitespace(mut bytes: &[u8]) -> &[u8] {
    while let Some((&first, rest)) = bytes.split_first() {
        if first.is_ascii_whitespace() {
            bytes = rest;
        } else {
            break;
        }
    }
    while let Some((&last, rest)) = bytes.split_last() {
        if last.is_ascii_whitespace() {
            bytes = rest;
        } else {
            break;
        }
    }
    bytes
}

fn process_ndjson_line(line: &[u8], guard: &mut TextStreamGuard) -> Result<LineOutcome, LlmError> {
    let event: Value =
        serde_json::from_slice(line).map_err(|_| LlmError::Parse("Ollama 响应格式错误".into()))?;
    if let Some(error) = event.get("error") {
        return Err(transport_error::event(error)
            .unwrap_or_else(|| LlmError::Provider("Ollama 生成失败，请检查模型设置".into())));
    }
    let finish = |text, status| {
        let count = |key: &str| event[key].as_u64().and_then(|n| u32::try_from(n).ok());
        finish_text(
            text,
            status,
            count("prompt_eval_count"),
            count("eval_count"),
            None,
        )
    };
    if let Some(message) = event.get("message") {
        if !message.is_object() {
            return Err(LlmError::Parse("Ollama 响应格式错误".into()));
        }
        if !message["refusal"].is_null() && message["refusal"] != "" {
            return finish(guard.take_text(), TextEnd::Refused).map(LineOutcome::Finished);
        }
        if !message["tool_calls"].is_null()
            && !message["tool_calls"].as_array().is_some_and(Vec::is_empty)
        {
            return Err(unexpected_tool());
        }
        if let Some(thinking) = message["thinking"].as_str() {
            if !thinking.is_empty() {
                guard.push_reasoning(thinking)?;
            }
        }
        match &message["content"] {
            Value::String(content) => {
                if !content.is_empty() {
                    guard.push_text(content)?;
                }
            }
            Value::Null => {}
            _ => return Err(LlmError::Parse("Ollama 响应格式错误".into())),
        }
    }
    if event["done"] == true {
        let status = match &event["done_reason"] {
            Value::Null => TextEnd::Complete,
            Value::String(reason) if reason == "stop" => TextEnd::Complete,
            Value::String(reason) if reason == "length" => TextEnd::Truncated,
            Value::String(reason) if reason == "content_filter" => TextEnd::Refused,
            _ => return Err(LlmError::Parse("Ollama 未返回有效的结束原因。".into())),
        };
        return finish(guard.take_text(), status).map(LineOutcome::Finished);
    }
    Ok(LineOutcome::Progress)
}

#[cfg(test)]
mod tests {
    use super::*;
    use genai::{
        adapter::AdapterKind,
        resolver::{AuthData, Endpoint},
        ModelIden,
    };
    use tokio::{
        io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader},
        net::TcpListener,
    };

    fn test_target(endpoint: String) -> ServiceTarget {
        ServiceTarget {
            endpoint: Endpoint::from_owned(endpoint),
            auth: AuthData::from_single(String::new()),
            model: ModelIden::new(AdapterKind::Ollama, "llama3"),
        }
    }

    fn test_request() -> LlmRequest {
        LlmRequest {
            tools: vec![],
            replay: None,
            model: "llama3".into(),
            system: None,
            messages: vec![],
            temperature: None,
            max_tokens: None,
            context_items: vec![],
            prompt_cache_key: None,
        }
    }

    async fn drain_request(socket: &mut BufReader<tokio::net::TcpStream>) {
        let mut line = String::new();
        socket.read_line(&mut line).await.unwrap();
        let mut content_length = 0usize;
        loop {
            line.clear();
            assert_ne!(socket.read_line(&mut line).await.unwrap(), 0);
            if line == "\r\n" {
                break;
            }
            if let Some(len) = line.to_ascii_lowercase().strip_prefix("content-length:") {
                content_length = len.trim().parse().unwrap();
            }
        }
        socket.read_exact(&mut vec![0; content_length]).await.unwrap();
    }

    #[tokio::test]
    async fn ndjson_rejects_oversized_line_and_text_cap_and_repetition() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let endpoint = format!("http://{}/", listener.local_addr().unwrap());

        let server = tokio::spawn(async move {
            // 1. Oversized single line without newline.
            {
                let (socket, _) = listener.accept().await.unwrap();
                let mut reader = BufReader::new(socket);
                drain_request(&mut reader).await;
                let mut sock = reader.into_inner();
                let body = format!("{{\"message\":{{\"content\":\"{}\"}}}}\n", "a".repeat(200));
                let resp = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/x-ndjson\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
                let _ = sock.write_all(resp.as_bytes()).await;
            }
            // 2. Cumulative text exceeding max_text_bytes across multiple small lines.
            {
                let (socket, _) = listener.accept().await.unwrap();
                let mut reader = BufReader::new(socket);
                drain_request(&mut reader).await;
                let mut sock = reader.into_inner();
                let body = concat!(
                    "{\"message\":{\"content\":\"0123456789abcdefghij\"},\"done\":false}\n",
                    "{\"message\":{\"content\":\"klmnopqrstuvwxyz0123\"},\"done\":false}\n",
                    "{\"message\":{\"content\":\"extra\"},\"done\":true,\"done_reason\":\"stop\"}\n"
                );
                let resp = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/x-ndjson\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
                let _ = sock.write_all(resp.as_bytes()).await;
            }
            // 3. Repetition loop.
            {
                let (socket, _) = listener.accept().await.unwrap();
                let mut reader = BufReader::new(socket);
                drain_request(&mut reader).await;
                let mut sock = reader.into_inner();
                let repeated = "loop-chunk! ".repeat(120);
                let body = format!(
                    "{{\"message\":{{\"content\":\"{repeated}\"}},\"done\":false}}\n{{\"done\":true,\"done_reason\":\"stop\"}}\n"
                );
                let resp = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/x-ndjson\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
                let _ = sock.write_all(resp.as_bytes()).await;
            }
        });

        let http = reqwest::Client::builder().no_proxy().build().unwrap();
        let policy = RepetitionPolicy::default();

        // 1. Oversized line rejected.
        let r1 = complete_with_limits(
            &http,
            test_target(endpoint.clone()),
            test_request(),
            Duration::from_secs(5),
            policy,
            64,
            4096,
        )
        .await;
        assert!(matches!(r1, Err(LlmError::Parse(_))), "{r1:?}");

        // 2. Cumulative text cap rejected.
        let r2 = complete_with_limits(
            &http,
            test_target(endpoint.clone()),
            test_request(),
            Duration::from_secs(5),
            policy,
            4096,
            32,
        )
        .await;
        assert!(matches!(r2, Err(LlmError::Parse(_))), "{r2:?}");

        // 3. Repetition rejected.
        let r3 = complete_with_limits(
            &http,
            test_target(endpoint),
            test_request(),
            Duration::from_secs(5),
            policy,
            16 * 1024,
            16 * 1024,
        )
        .await;
        assert!(matches!(r3, Err(LlmError::Repetition)), "{r3:?}");

        server.await.unwrap();
    }

    #[tokio::test]
    async fn ndjson_whitespace_keepalive_does_not_extend_idle_deadline() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let endpoint = format!("http://{}/", listener.local_addr().unwrap());
        let server = tokio::spawn(async move {
            let (socket, _) = listener.accept().await.unwrap();
            let mut reader = BufReader::new(socket);
            drain_request(&mut reader).await;
            let mut sock = reader.into_inner();
            let header = "HTTP/1.1 200 OK\r\nContent-Type: application/x-ndjson\r\nTransfer-Encoding: chunked\r\n\r\n";
            if sock.write_all(header.as_bytes()).await.is_err() {
                return;
            }
            for _ in 0..20 {
                if sock.write_all(b"1\r\n\n\r\n").await.is_err() {
                    return;
                }
                let _ = sock.flush().await;
                tokio::time::sleep(Duration::from_millis(30)).await;
            }
        });

        let http = reqwest::Client::builder().no_proxy().build().unwrap();
        let res = complete_with_limits(
            &http,
            test_target(endpoint),
            test_request(),
            Duration::from_millis(140),
            RepetitionPolicy::default(),
            4096,
            4096,
        )
        .await;
        assert!(
            matches!(
                res,
                Err(LlmError::Transient {
                    kind: TransientKind::Timeout,
                    ..
                })
            ),
            "{res:?}"
        );
        server.abort();
    }
}
