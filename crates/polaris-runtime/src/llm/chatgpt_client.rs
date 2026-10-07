use super::{chatgpt::ChatGptAuth, LlmClient, LlmError, LlmRequest, LlmResponse, TokenUsage};
use async_trait::async_trait;
use futures_util::StreamExt;
use serde_json::{json, Value};
use std::sync::Arc;

pub struct ChatGptClient {
    auth: Arc<ChatGptAuth>,
    provider_id: String,
    http: reqwest::Client,
}
impl ChatGptClient {
    pub fn new(auth: Arc<ChatGptAuth>, provider_id: String) -> Self {
        Self {
            auth,
            provider_id,
            http: reqwest::Client::new(),
        }
    }
}
#[async_trait]
impl LlmClient for ChatGptClient {
    async fn compact(&self, request: LlmRequest) -> Result<super::CompactResponse, LlmError> {
        let token = self
            .auth
            .access_token(&self.provider_id)
            .await
            .map_err(|e| LlmError::Provider(e.to_string()))?;
        super::remote_compaction::compact(&self.http, "https://api.openai.com/v1", &token, request)
            .await
    }
    async fn complete(&self, request: LlmRequest) -> Result<LlmResponse, LlmError> {
        let token = self
            .auth
            .access_token(&self.provider_id)
            .await
            .map_err(|e| LlmError::Provider(e.to_string()))?;
        let input = request.response_input();
        let mut body = json!({"model":request.model.0,"input":input,"store":false,"stream":true});
        if let Some(max) = request.max_tokens {
            body["max_output_tokens"] = max.into();
        }
        let response = self
            .http
            .post("https://api.openai.com/v1/responses")
            .bearer_auth(token)
            .json(&body)
            .send()
            .await
            .map_err(provider_error)?;
        if !response.status().is_success() {
            let status = response.status();
            let error: Value = response.json().await.map_err(provider_error)?;
            if super::context_length_error(&error["error"].to_string()) {
                return Err(LlmError::ContextLength);
            }
            return Err(LlmError::Provider(format!(
                "HTTP {status}: {}",
                response_error(&error["error"])
            )));
        }
        let mut stream = response.bytes_stream();
        let mut buffer = Vec::new();
        let mut result = ResponseStream::default();
        while let Some(bytes) = stream.next().await {
            buffer.extend_from_slice(&bytes.map_err(provider_error)?);
            while let Some(end) = buffer.iter().position(|b| *b == b'\n') {
                let line = String::from_utf8(buffer.drain(..=end).collect())
                    .map_err(|e| LlmError::Parse(e.to_string()))?;
                result.line(line.trim_end_matches(['\r', '\n']))?;
            }
        }
        result.finish()
    }
}
fn provider_error(error: reqwest::Error) -> LlmError {
    LlmError::Provider(error.without_url().to_string())
}
fn response_error(error: &Value) -> String {
    let code = error["code"].as_str().unwrap_or("unknown_error");
    match code {
        "subscription_sharing_usage_limit_exceeded" => {
            "ChatGPT 应用额度已用完，请在 ChatGPT 设置中查看用量".into()
        }
        "subscription_sharing_user_not_eligible" => "当前账号或工作区无法使用 ChatGPT 订阅".into(),
        "subscription_sharing_usage_unavailable" => "暂时无法查询 ChatGPT 额度，请稍后重试".into(),
        _ => format!(
            "{code}: {}",
            error["message"].as_str().unwrap_or("请求未完成")
        ),
    }
}
#[derive(Default)]
struct ResponseStream {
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
            let event: Value =
                serde_json::from_str(&data).map_err(|e| LlmError::Parse(e.to_string()))?;
            match event["type"].as_str() {
                Some("response.output_text.delta") => self.text.push_str(
                    event["delta"]
                        .as_str()
                        .ok_or_else(|| LlmError::Parse("text delta 缺失".into()))?,
                ),
                Some("response.completed") => {
                    self.completed = true;
                    let usage = &event["response"]["usage"];
                    self.usage = TokenUsage {
                        input_tokens: usage["input_tokens"].as_u64().unwrap_or(0) as u32,
                        output_tokens: usage["output_tokens"].as_u64().unwrap_or(0) as u32,
                    };
                }
                Some("response.failed") => {
                    if super::context_length_error(&event["response"]["error"].to_string()) {
                        return Err(LlmError::ContextLength);
                    }
                    return Err(LlmError::Provider(response_error(
                        &event["response"]["error"],
                    )));
                }
                Some("error") => {
                    if super::context_length_error(&event.to_string()) {
                        return Err(LlmError::ContextLength);
                    }
                    return Err(LlmError::Provider(response_error(&event)));
                }
                Some("response.incomplete") => {
                    return Err(LlmError::Parse("ChatGPT 响应未完成".into()))
                }
                _ => {}
            }
        } else if let Some(data) = line.strip_prefix("data:") {
            if !self.data.is_empty() {
                self.data.push('\n');
            }
            self.data.push_str(data.trim_start());
        }
        Ok(())
    }
    fn finish(self) -> Result<LlmResponse, LlmError> {
        if !self.completed {
            return Err(LlmError::Parse("ChatGPT 响应流中断，请重试".into()));
        }
        if self.text.trim().is_empty() {
            return Err(LlmError::Parse("ChatGPT 未返回文本".into()));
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
        event(&mut stream,json!({"type":"response.completed","response":{"usage":{"input_tokens":17,"output_tokens":3}}})).unwrap();
        let result = stream.finish().unwrap();
        assert_eq!(result.text, "完成");
        assert_eq!(result.usage.total(), 20);
    }
}
