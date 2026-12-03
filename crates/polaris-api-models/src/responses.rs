use super::{transport_error, LlmError, LlmRequest, LlmResponse, TokenUsage, TransientKind};
use futures_util::StreamExt;
use serde_json::{json, Value};

pub async fn complete(
    http: &reqwest::Client,
    endpoint: &str,
    token: Option<&str>,
    request: LlmRequest,
) -> Result<LlmResponse, LlmError> {
    let has_images = request.has_images();
    let mut body = parameters(&request);
    body["input"] = request.response_input().into();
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
        if let Some(error) = transport_error::http(status.as_u16(), &body, retry_after) {
            return Err(error);
        }
        let error = serde_json::from_str::<Value>(&body).unwrap_or_default();
        return Err(LlmError::Provider(
            subscription_error(&error["error"])
                .unwrap_or_else(|| {
                    let detail = super::http_error(status.as_u16());
                    if has_images && (status.as_u16() == 400 || status.as_u16() == 422) {
                        format!("{detail}；请确认当前模型及连接支持图片输入，或移除图片后重试")
                    } else {
                        detail
                    }
                }),
        ));
    }
    let mut stream = response.bytes_stream();
    let mut buffer = Vec::new();
    let mut result = ResponseStream::default();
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
    result.finish()
}
pub(crate) fn parameters(request: &LlmRequest) -> Value {
    let mut body = json!({"model":request.model.0,"store":false,"stream":true});
    if let Some(effort) = request.reasoning_effort {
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

fn subscription_error(error: &Value) -> Option<String> {
    Some(match error["code"].as_str()? {
        "subscription_sharing_usage_limit_exceeded" => {
            "ChatGPT 应用额度已用完，请在 ChatGPT 设置中查看用量".into()
        }
        "subscription_sharing_user_not_eligible" => "当前账号或工作区无法使用 ChatGPT 订阅".into(),
        "subscription_sharing_usage_unavailable" => "暂时无法查询 ChatGPT 额度，请稍后重试".into(),
        _ => return None,
    })
}

fn response_error(error: &Value) -> LlmError {
    if super::context_length_error(&error.to_string()) {
        return LlmError::ContextLength;
    }
    if let Some(error) = transport_error::event(error) {
        return error;
    }
    LlmError::Provider(subscription_error(error).unwrap_or_else(|| {
        let detail = error.to_string().to_ascii_lowercase();
        if detail.contains("image") || detail.contains("vision") {
            "模型拒绝了图片输入；请选用支持视觉的模型或移除图片后重试".into()
        } else {
            "模型响应失败，请重试".into()
        }
    }))
}
#[derive(Default)]
pub(crate) struct ResponseStream {
    data: String,
    text: String,
    usage: TokenUsage,
    completed: bool,
}
impl ResponseStream {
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
            Some("response.completed") => {
                self.completed = true;
                self.usage = super::responses_usage(&event["response"]["usage"]);
            }
            Some("response.failed") => return Err(response_error(&event["response"]["error"])),
            Some("error") => return Err(response_error(event.get("error").unwrap_or(event))),
            Some("response.incomplete") => {
                return Err(LlmError::Parse("模型生成未完成，请重试".into()))
            }
            _ => {}
        }
        Ok(())
    }

    pub(crate) fn finish(self) -> Result<LlmResponse, LlmError> {
        if !self.completed {
            return Err(LlmError::transient(TransientKind::InterruptedStream));
        }
        if self.text.trim().is_empty() {
            return Err(LlmError::Parse("模型未返回文本".into()));
        }
        Ok(LlmResponse {
            text: self.text,
            usage: self.usage,
        })
    }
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
        let result = complete(&http, &endpoint, None, LlmRequest {
            model: "gpt-test".into(), system: None, messages: vec![],
            temperature: None, max_tokens: None, context_items: vec![], prompt_cache_key: None, reasoning_effort: None,
        }).await;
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
        assert!(event(&mut stream,json!({"type":"response.failed","response":{"error":{"code":"subscription_sharing_usage_limit_exceeded"}}})).unwrap_err().to_string().contains("额度"));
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
