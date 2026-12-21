//! Native hosted image-generation tool over the configured Responses endpoint.
//! Never inject image bytes into the text/reasoning replay history.
use std::time::Duration;

use futures_util::StreamExt;
use polaris_plugin_sdk::{
    llm::{GeneratedImage, ImageGenerationRequest, LlmError, TransientKind},
    plugin_io::WorkerPolicy,
};
use reqwest::header::CONTENT_TYPE;
use serde_json::{json, Value};
use tokio::time::{timeout_at, Instant};

use crate::{
    http_error, read_bounded_error_body, responses::ErrorMapper, responses_usage, transport_error,
    MAX_ERROR_BODY_BYTES,
};

const MAX_RESPONSE_BYTES: usize = 64 * 1024 * 1024;
const MAX_IMAGE_BASE64: usize = 22_369_624;
const SHRINK_BUFFER_THRESHOLD: usize = 64 * 1024;

fn parse_image(response: &Value) -> Result<GeneratedImage, LlmError> {
    if response["status"] != "completed" {
        return Err(LlmError::Provider("图像生成未完成".into()));
    }
    let image = response["output"]
        .as_array()
        .into_iter()
        .flatten()
        .find(|item| item["type"] == "image_generation_call" && item["status"] == "completed")
        .and_then(|item| item["result"].as_str())
        .filter(|data| !data.is_empty() && data.len() <= MAX_IMAGE_BASE64)
        .ok_or_else(|| LlmError::Parse("图像生成没有返回有效的 PNG 数据".into()))?;
    Ok(GeneratedImage {
        data: image.to_owned(),
        usage: responses_usage(&response["usage"]),
    })
}

pub async fn generate(
    http: &reqwest::Client,
    endpoint: &str,
    token: Option<&str>,
    request: ImageGenerationRequest,
    mapper: ErrorMapper,
) -> Result<GeneratedImage, LlmError> {
    let idle = WorkerPolicy::default().model_idle;
    generate_with_idle(http, endpoint, token, request, mapper, idle).await
}

pub async fn generate_with_idle(
    http: &reqwest::Client,
    endpoint: &str,
    token: Option<&str>,
    request: ImageGenerationRequest,
    mapper: ErrorMapper,
    idle: Duration,
) -> Result<GeneratedImage, LlmError> {
    generate_inner(http, endpoint, token, request, mapper, idle, MAX_RESPONSE_BYTES).await
}

async fn generate_inner(
    http: &reqwest::Client,
    endpoint: &str,
    token: Option<&str>,
    request: ImageGenerationRequest,
    mapper: ErrorMapper,
    idle: Duration,
    max_event_bytes: usize,
) -> Result<GeneratedImage, LlmError> {
    if !matches!(
        request.size.as_str(),
        "auto" | "1024x1024" | "1536x1024" | "1024x1536"
    ) || request.prompt.trim().is_empty()
        || request.prompt.len() > 32000
    {
        return Err(LlmError::Parse("图像生成参数无效".into()));
    }
    let mut outbound = http
        .post(format!("{}/responses", endpoint.trim_end_matches('/')))
        .json(&json!({
            "model": request.model.id,
            "reasoning": {"effort": request.model.effort},
            "input": request.prompt,
            "store": false,
            "stream": true,
            "tools": [{"type": "image_generation", "size": request.size, "output_format": "png"}],
            "tool_choice": {"type": "image_generation"}
        }));
    if let Some(token) = token.filter(|t| !t.is_empty()) {
        outbound = outbound.bearer_auth(token);
    }
    // An interrupted image operation may have already been billed. Never
    // automatically replay it through the text-completion retry wrapper.
    let response = outbound.send().await.map_err(transport_error::reqwest)?;
    let status = response.status();
    let deadline = Instant::now() + idle;
    if !status.is_success() {
        let body = timeout_at(deadline, read_bounded_error_body(response, MAX_ERROR_BODY_BYTES))
            .await
            .unwrap_or_default();
        let error = serde_json::from_str::<Value>(&body).unwrap_or_default();
        if let Some(error) = mapper.and_then(|map| map(error.get("error").unwrap_or(&error))) {
            return Err(error);
        }
        return Err(LlmError::Provider(format!(
            "原生图像生成不可用：{}；当前账号或模型可能未开放此工具",
            http_error(status.as_u16())
        )));
    }

    let content_type = response
        .headers()
        .get(CONTENT_TYPE)
        .and_then(|value| value.to_str().ok())
        .map(str::to_ascii_lowercase)
        .unwrap_or_default();
    let initial_mode = if content_type.contains("application/json") {
        StreamMode::Json(Vec::new())
    } else if content_type.contains("text/event-stream") {
        StreamMode::Sse(ImageSseParser::new(max_event_bytes))
    } else {
        StreamMode::Sniff(Vec::new())
    };

    read_image_stream(response, initial_mode, mapper, idle, max_event_bytes).await
}

enum StreamMode {
    Sniff(Vec<u8>),
    Json(Vec<u8>),
    Sse(ImageSseParser),
}

async fn read_image_stream(
    response: reqwest::Response,
    mut mode: StreamMode,
    mapper: ErrorMapper,
    idle: Duration,
    max_event_bytes: usize,
) -> Result<GeneratedImage, LlmError> {
    let mut stream = response.bytes_stream();
    let mut deadline = Instant::now() + idle;

    loop {
        let chunk = match timeout_at(deadline, stream.next()).await {
            Ok(Some(Ok(bytes))) => bytes,
            Ok(None) => break,
            Ok(Some(Err(error))) => return Err(transport_error::reqwest(error)),
            Err(_) => return Err(LlmError::transient(TransientKind::Timeout)),
        };

        if let StreamMode::Sniff(ref mut buf) = mode {
            if buf.len().saturating_add(chunk.len()) > max_event_bytes {
                return Err(LlmError::Parse("图像响应过大".into()));
            }
            buf.extend_from_slice(&chunk);
            if let Some(&first) = buf.iter().find(|b| !b.is_ascii_whitespace()) {
                let initial = std::mem::take(buf);
                if first == b'{' {
                    mode = StreamMode::Json(initial);
                    continue;
                } else {
                    let mut parser = ImageSseParser::new(max_event_bytes);
                    match parser.feed_chunk(&initial, mapper)? {
                        SseOutcome::Terminal(result) => return result,
                        SseOutcome::Continue { progress } => {
                            if progress {
                                deadline = Instant::now() + idle;
                            }
                        }
                    }
                    mode = StreamMode::Sse(parser);
                    continue;
                }
            }
            continue;
        }

        match &mut mode {
            StreamMode::Json(body) => {
                if body.len().saturating_add(chunk.len()) > max_event_bytes {
                    return Err(LlmError::Parse("图像响应过大".into()));
                }
                body.extend_from_slice(&chunk);
            }
            StreamMode::Sse(parser) => match parser.feed_chunk(&chunk, mapper)? {
                SseOutcome::Terminal(result) => return result,
                SseOutcome::Continue { progress } => {
                    if progress {
                        deadline = Instant::now() + idle;
                    }
                }
            },
            StreamMode::Sniff(_) => unreachable!(),
        }
    }

    match mode {
        StreamMode::Json(body) => {
            let value = serde_json::from_slice::<Value>(&body)
                .map_err(|_| LlmError::Parse("图像响应格式错误".into()))?;
            parse_image(&value)
        }
        StreamMode::Sse(mut parser) => match parser.finish(mapper)? {
            Some(result) => result,
            None => Err(LlmError::transient(TransientKind::InterruptedStream)),
        },
        StreamMode::Sniff(_) => Err(LlmError::transient(TransientKind::InterruptedStream)),
    }
}

enum SseOutcome {
    Continue { progress: bool },
    Terminal(Result<GeneratedImage, LlmError>),
}

struct ImageSseParser {
    pending: Vec<u8>,
    data: String,
    max_event_bytes: usize,
}

impl ImageSseParser {
    fn new(max_event_bytes: usize) -> Self {
        Self {
            pending: Vec::new(),
            data: String::new(),
            max_event_bytes,
        }
    }

    fn clear_pending(&mut self) {
        self.pending.clear();
        if self.pending.capacity() > SHRINK_BUFFER_THRESHOLD {
            self.pending.shrink_to(0);
        }
    }

    fn clear_data(&mut self) {
        self.data.clear();
        if self.data.capacity() > SHRINK_BUFFER_THRESHOLD {
            self.data.shrink_to(0);
        }
    }

    fn feed_chunk(&mut self, chunk: &[u8], mapper: ErrorMapper) -> Result<SseOutcome, LlmError> {
        let mut progress = false;
        for part in chunk.split_inclusive(|&b| b == b'\n') {
            if self.pending.len().saturating_add(part.len()) > self.max_event_bytes {
                self.clear_pending();
                self.clear_data();
                return Err(LlmError::Parse("图像响应过大".into()));
            }
            if !part.ends_with(b"\n") {
                self.pending.extend_from_slice(part);
                break;
            }
            let outcome = if self.pending.is_empty() {
                let line = std::str::from_utf8(part)
                    .map_err(|_| LlmError::Parse("图像响应格式错误".into()))?;
                self.feed_line(line.trim_end_matches(['\r', '\n']), mapper)?
            } else {
                self.pending.extend_from_slice(part);
                let buffered = std::mem::take(&mut self.pending);
                let res = match std::str::from_utf8(&buffered) {
                    Ok(line) => self.feed_line(line.trim_end_matches(['\r', '\n']), mapper),
                    Err(_) => Err(LlmError::Parse("图像响应格式错误".into())),
                };
                if buffered.capacity() <= SHRINK_BUFFER_THRESHOLD {
                    let mut reusable = buffered;
                    reusable.clear();
                    self.pending = reusable;
                }
                res?
            };
            match outcome {
                SseOutcome::Terminal(result) => return Ok(SseOutcome::Terminal(result)),
                SseOutcome::Continue { progress: p } => progress |= p,
            }
        }
        Ok(SseOutcome::Continue { progress })
    }

    fn finish(&mut self, mapper: ErrorMapper) -> Result<Option<Result<GeneratedImage, LlmError>>, LlmError> {
        if !self.pending.is_empty() {
            let buffered = std::mem::take(&mut self.pending);
            let line = std::str::from_utf8(&buffered)
                .map_err(|_| LlmError::Parse("图像响应格式错误".into()))?;
            if let SseOutcome::Terminal(result) =
                self.feed_line(line.trim_end_matches(['\r', '\n']), mapper)?
            {
                return Ok(Some(result));
            }
        }
        if !self.data.is_empty() {
            if let SseOutcome::Terminal(result) = self.feed_line("", mapper)? {
                return Ok(Some(result));
            }
        }
        Ok(None)
    }

    fn feed_line(&mut self, line: &str, mapper: ErrorMapper) -> Result<SseOutcome, LlmError> {
        if line.is_empty() {
            if self.data.is_empty() {
                return Ok(SseOutcome::Continue { progress: false });
            }
            let payload = std::mem::take(&mut self.data);
            let trimmed = payload.trim();
            if trimmed.is_empty() || trimmed == "[DONE]" {
                if payload.capacity() <= SHRINK_BUFFER_THRESHOLD {
                    let mut reusable = payload;
                    reusable.clear();
                    self.data = reusable;
                }
                return Ok(SseOutcome::Continue { progress: false });
            }
            let parsed = serde_json::from_str::<Value>(trimmed);
            if payload.capacity() <= SHRINK_BUFFER_THRESHOLD {
                let mut reusable = payload;
                reusable.clear();
                self.data = reusable;
            }
            let event = parsed.map_err(|_| LlmError::Parse("图像响应格式错误".into()))?;
            // The terminal response owns the completed tool result; partial images
            // and successful-looking intermediate tool events are discarded immediately.
            return match event["type"].as_str() {
                Some("response.completed") => Ok(SseOutcome::Terminal(parse_image(&event["response"]))),
                Some("error" | "response.failed" | "response.incomplete") => {
                    let error = event
                        .get("error")
                        .or_else(|| event["response"].get("error"))
                        .unwrap_or(&event);
                    if let Some(mapped) = mapper.and_then(|map| map(error)) {
                        return Ok(SseOutcome::Terminal(Err(mapped)));
                    }
                    Ok(SseOutcome::Terminal(Err(LlmError::Provider(
                        "原生图像生成失败或未完成".into(),
                    ))))
                }
                Some("ping" | "keepalive") => Ok(SseOutcome::Continue { progress: false }),
                _ => Ok(SseOutcome::Continue { progress: true }),
            };
        }

        if let Some(raw_data) = line.strip_prefix("data:") {
            let piece = raw_data.strip_prefix(' ').unwrap_or(raw_data);
            let extra = piece.len().saturating_add(usize::from(!self.data.is_empty()));
            if self.data.len().saturating_add(extra) > self.max_event_bytes {
                self.clear_data();
                return Err(LlmError::Parse("图像响应过大".into()));
            }
            if !self.data.is_empty() {
                self.data.push('\n');
            }
            self.data.push_str(piece);
        }
        // Comments (e.g. `: heartbeat`) and metadata fields do not advance progress.
        Ok(SseOutcome::Continue { progress: false })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_request() -> ImageGenerationRequest {
        ImageGenerationRequest {
            model: polaris_plugin_sdk::llm::ModelId::new("gpt-test")
                .with_effort(polaris_plugin_sdk::llm::ReasoningEffort::new("high").unwrap()),
            prompt: "A concept image".into(),
            size: "1536x1024".into(),
        }
    }

    async fn read_http_request(
        socket: &mut tokio::io::BufReader<tokio::net::TcpStream>,
    ) -> Value {
        use tokio::io::{AsyncBufReadExt, AsyncReadExt};
        let mut line = String::new();
        socket.read_line(&mut line).await.unwrap();
        assert!(line.starts_with("POST /v1/responses "));
        let mut length = None;
        loop {
            line.clear();
            assert_ne!(socket.read_line(&mut line).await.unwrap(), 0);
            if line == "\r\n" {
                break;
            }
            if let Some(n) = line.to_ascii_lowercase().strip_prefix("content-length:") {
                length = Some(n.trim().parse::<usize>().unwrap());
            }
        }
        let mut bytes = vec![0; length.unwrap()];
        socket.read_exact(&mut bytes).await.unwrap();
        serde_json::from_slice(&bytes).unwrap()
    }

    #[tokio::test]
    async fn native_tool_request_and_sse_delivery() {
        use tokio::{io::{AsyncWriteExt, BufReader}, net::TcpListener};
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let endpoint = format!("http://{}/v1", listener.local_addr().unwrap());
        let server = tokio::spawn(async move {
            let (socket, _) = listener.accept().await.unwrap();
            let mut socket = BufReader::new(socket);
            let body = read_http_request(&mut socket).await;
            assert_eq!(body["model"], "gpt-test");
            assert_eq!(body["reasoning"], json!({"effort": "high"}));
            assert_eq!(body["input"], "A concept image");
            assert_eq!(body["tool_choice"]["type"], "image_generation");
            assert_eq!(body["tools"][0]["output_format"], "png");
            assert_eq!(body["tools"][0]["size"], "1536x1024");
            let event = json!({"type":"response.completed","response":{"status":"completed",
                "output":[{"type":"image_generation_call","status":"completed","result":"aW1hZ2U="}],
                "usage":{"input_tokens":11,"output_tokens":21}}});
            let sse = format!("data: {event}\n\n");
            socket
                .write_all(
                    format!(
                        "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{sse}",
                        sse.len()
                    )
                    .as_bytes(),
                )
                .await
                .unwrap();
        });
        let http = reqwest::Client::builder()
            .no_proxy()
            .timeout(Duration::from_secs(5))
            .build()
            .unwrap();
        let image = generate(&http, &endpoint, None, sample_request(), None)
            .await
            .unwrap();
        assert_eq!(image.data, "aW1hZ2U=");
        assert_eq!(image.usage.total(), 32);
        server.await.unwrap();
    }

    #[tokio::test]
    async fn sse_supports_multiline_data_discards_previews_and_stops_immediately() {
        use tokio::{io::{AsyncWriteExt, BufReader}, net::TcpListener};
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let endpoint = format!("http://{}/v1", listener.local_addr().unwrap());
        let (done_tx, done_rx) = tokio::sync::oneshot::channel::<()>();
        let server = tokio::spawn(async move {
            let (socket, _) = listener.accept().await.unwrap();
            let mut socket = BufReader::new(socket);
            let _ = read_http_request(&mut socket).await;
            let header = "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nTransfer-Encoding: chunked\r\n\r\n";
            socket.write_all(header.as_bytes()).await.unwrap();

            // Send 3 large intermediate preview events whose aggregate size exceeds the single-event cap (2048).
            let preview_payload = "A".repeat(1200);
            for _ in 0..3 {
                let preview = format!(
                    "data: {{\"type\":\"response.image_generation_call.partial_image\",\"partial_image_b64\":\"{preview_payload}\"}}\r\n\r\n"
                );
                let chunk = format!("{:x}\r\n{preview}\r\n", preview.len());
                socket.write_all(chunk.as_bytes()).await.unwrap();
            }

            // Send a multi-line `data:` completed event, and intentionally hold the socket open without closing.
            let completed = concat!(
                "data: {\"type\":\"response.completed\",\r\n",
                "data: \"response\":{\"status\":\"completed\",\r\n",
                "data: \"output\":[{\"type\":\"image_generation_call\",\"status\":\"completed\",\"result\":\"aW1hZ2U=\"}],\r\n",
                "data: \"usage\":{\"input_tokens\":3,\"output_tokens\":4}}}\r\n\r\n"
            );
            let chunk = format!("{:x}\r\n{completed}\r\n", completed.len());
            socket.write_all(chunk.as_bytes()).await.unwrap();
            socket.flush().await.unwrap();

            // Wait until the client has already returned without waiting for EOF.
            let _ = done_rx.await;
        });

        let http = reqwest::Client::builder()
            .no_proxy()
            .build()
            .unwrap();
        let image = tokio::time::timeout(
            Duration::from_secs(3),
            generate_inner(
                &http,
                &endpoint,
                None,
                sample_request(),
                None,
                Duration::from_secs(5),
                2048,
            ),
        )
        .await
        .expect("should stop immediately upon response.completed without waiting for EOF")
        .unwrap();
        assert_eq!(image.data, "aW1hZ2U=");
        assert_eq!(image.usage.total(), 7);
        let _ = done_tx.send(());
        server.await.unwrap();
    }

    #[tokio::test]
    async fn sse_heartbeats_do_not_extend_idle_progress_deadline() {
        use tokio::{io::{AsyncWriteExt, BufReader}, net::TcpListener};
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let endpoint = format!("http://{}/v1", listener.local_addr().unwrap());
        let server = tokio::spawn(async move {
            let (socket, _) = listener.accept().await.unwrap();
            let mut socket = BufReader::new(socket);
            let _ = read_http_request(&mut socket).await;
            let header = "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nTransfer-Encoding: chunked\r\n\r\n";
            if socket.write_all(header.as_bytes()).await.is_err() {
                return;
            }
            for _ in 0..20 {
                let hb = ": heartbeat\n\n";
                let chunk = format!("{:x}\r\n{hb}\r\n", hb.len());
                if socket.write_all(chunk.as_bytes()).await.is_err() {
                    return;
                }
                let _ = socket.flush().await;
                tokio::time::sleep(Duration::from_millis(40)).await;
            }
        });

        let http = reqwest::Client::builder().no_proxy().build().unwrap();
        let result = generate_with_idle(
            &http,
            &endpoint,
            None,
            sample_request(),
            None,
            Duration::from_millis(180),
        )
        .await;
        assert!(
            matches!(
                result,
                Err(LlmError::Transient {
                    kind: TransientKind::Timeout,
                    ..
                })
            ),
            "{result:?}"
        );
        server.abort();
    }

    #[tokio::test]
    async fn sse_stops_immediately_on_failed_terminal_event() {
        use tokio::{io::{AsyncWriteExt, BufReader}, net::TcpListener};
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let endpoint = format!("http://{}/v1", listener.local_addr().unwrap());
        let (done_tx, done_rx) = tokio::sync::oneshot::channel::<()>();
        let server = tokio::spawn(async move {
            let (socket, _) = listener.accept().await.unwrap();
            let mut socket = BufReader::new(socket);
            let _ = read_http_request(&mut socket).await;
            let header = "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nTransfer-Encoding: chunked\r\n\r\n";
            socket.write_all(header.as_bytes()).await.unwrap();
            let failed = "data: {\"type\":\"response.failed\",\"response\":{\"error\":{\"message\":\"boom\"}}}\n\n";
            let chunk = format!("{:x}\r\n{failed}\r\n", failed.len());
            socket.write_all(chunk.as_bytes()).await.unwrap();
            socket.flush().await.unwrap();
            let _ = done_rx.await;
        });

        let http = reqwest::Client::builder().no_proxy().build().unwrap();
        let result = tokio::time::timeout(
            Duration::from_secs(3),
            generate_with_idle(
                &http,
                &endpoint,
                None,
                sample_request(),
                None,
                Duration::from_secs(5),
            ),
        )
        .await
        .expect("should stop immediately upon response.failed")
        .unwrap_err();
        assert!(matches!(result, LlmError::Provider(_)), "{result:?}");
        let _ = done_tx.send(());
        server.await.unwrap();
    }

    #[test]
    fn only_completed_image_results_are_delivered() {
        let completed = json!({"status":"completed","output":[{"type":"image_generation_call","status":"completed","result":"aW1hZ2U="}],"usage":{"input_tokens":12,"output_tokens":20}});
        let result = parse_image(&completed).unwrap();
        assert_eq!(result.data, "aW1hZ2U=");
        assert_eq!(result.usage.total(), 32);
        assert!(parse_image(&json!({"status":"incomplete","output":completed["output"]})).is_err());
        assert!(parse_image(&json!({"status":"completed","output":[{"type":"message","content":"image generated"}]})).is_err());
    }
}
