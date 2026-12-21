//! Responses /compact retains the complete opaque output window for continuation.
use super::{
    read_bounded_bytes, read_bounded_error_body, transport_error, CompactResponse, LlmError,
    LlmRequest, MAX_ERROR_BODY_BYTES,
};
use serde_json::{json, Value};

/// Maximum bytes read from a successful `/responses/compact` response.
pub(crate) const MAX_COMPACT_BODY_BYTES: usize = 32 * 1024 * 1024;

pub async fn compact(
    http: &reqwest::Client,
    endpoint: &str,
    token: &str,
    scope: &str,
    request: LlmRequest,
    error_mapper: super::responses::ErrorMapper,
) -> Result<CompactResponse, LlmError> {
    compact_with_limit(
        http,
        endpoint,
        token,
        scope,
        request,
        error_mapper,
        MAX_COMPACT_BODY_BYTES,
    )
    .await
}

async fn compact_with_limit(
    http: &reqwest::Client,
    endpoint: &str,
    token: &str,
    scope: &str,
    request: LlmRequest,
    error_mapper: super::responses::ErrorMapper,
    max_body_bytes: usize,
) -> Result<CompactResponse, LlmError> {
    let previous = request.replay.ok_or_else(|| {
        LlmError::Parse("远程压缩需要原始 provider replay，拒绝重构历史".into())
    })?;
    let expected_scope = format!("{}:{}", endpoint.trim_end_matches('/'), scope);
    if previous.scope != expected_scope
        || previous.parameters["model"].as_str() != Some(request.model.id.as_str())
        || previous.parameters["prompt_cache_key"].as_str() != request.prompt_cache_key.as_deref()
        || previous.sent_len > previous.input.len() || previous.input.is_empty()
    {
        return Err(LlmError::Parse("远程压缩的原始模型、连接或缓存键不匹配，原上下文已保留".into()));
    }
    // The same exact input items and cache key that normal continuation
    // would send. No synthetic tool calls or duplicate instructions.
    let mut body = json!({
        "model": request.model.id, "reasoning": {"effort": request.model.effort},
        "input": previous.input
    });
    for key in ["prompt_cache_key", "prompt_cache_options", "prompt_cache_retention", "image", "service_tier", "safety_identifier"] {
        if let Some(value) = previous.parameters.get(key) {
            body[key] = value.clone();
        }
    }
    let mut outbound = http
        .post(format!(
            "{}/responses/compact",
            endpoint.trim_end_matches('/')
        ))
        .json(&body);
    if !token.is_empty() {
        outbound = outbound.bearer_auth(token);
    }
    let response = outbound.send().await.map_err(transport_error::reqwest)?;
    let status = response.status();
    let retry_after = transport_error::retry_after(response.headers());
    if !status.is_success() {
        let raw = read_bounded_error_body(response, MAX_ERROR_BODY_BYTES).await;
        let parsed = serde_json::from_str::<Value>(&raw).unwrap_or_default();
        if let Some(error) = error_mapper.and_then(|map| map(parsed.get("error").unwrap_or(&parsed))) {
            return Err(error);
        }
        if let Some(error) = transport_error::http(status.as_u16(), &raw, retry_after) {
            return Err(error);
        }
        let message = match status.as_u16() {
            401 => "远程压缩认证失败，请检查模型账号或凭据".into(),
            403 => "当前账号无权使用远程压缩".into(),
            404 | 405 | 501 => {
                "当前接口不支持 /responses/compact，请更换支持远程压缩的 Responses 接口".into()
            }
            429 => "远程压缩达到接口用量或速率限制，请稍后重试".into(),
            _ => format!(
                "远程压缩失败（HTTP {}），请检查模型和接口支持",
                status.as_u16()
            ),
        };
        return Err(LlmError::Provider(message));
    }
    let raw = read_bounded_bytes(response, max_body_bytes).await?;
    let data: Value =
        serde_json::from_slice(&raw).map_err(|_| LlmError::Parse("远程压缩接口返回格式错误".into()))?;
    parse(data)
}

fn parse(data: Value) -> Result<CompactResponse, LlmError> {
    let output = data["output"]
        .as_array()
        .filter(|items| !items.is_empty())
        .ok_or_else(|| LlmError::Parse("远程压缩未返回上下文，原始历史已保留".into()))?;
    if !output.iter().any(|item| {
        item["type"] == "compaction"
            && item["encrypted_content"]
                .as_str()
                .is_some_and(|content| !content.is_empty())
    }) {
        return Err(LlmError::Parse(
            "远程压缩缺少加密压缩项，原始历史已保留".into(),
        ));
    }
    Ok(CompactResponse {
        output: output.clone(),
        usage: super::responses_usage(&data["usage"]),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn compact_output_is_retained_whole_including_unknown_item_fields() {
        let output = json!([{"type":"message","role":"user","content":[{"type":"input_text","text":"goal"}]}, {"type":"compaction","id":"cmp","encrypted_content":"opaque","additional":"preserve"}, {"type":"reasoning","id":"retained","encrypted_content":"reasoning"}]);
        let parsed =
            parse(json!({"output":output,"usage":{"input_tokens":21,"output_tokens":4}})).unwrap();
        assert_eq!(parsed.output, output.as_array().unwrap().clone());
        assert_eq!(parsed.usage.total(), 25);
        for value in [
            json!({"output":[]}),
            json!({"output":[{"type":"message"}]}),
            json!({"output":[{"type":"compaction","encrypted_content":""}]}),
        ] {
            assert!(parse(value).is_err());
        }
    }

    #[tokio::test]
    async fn compact_omits_auth_when_token_empty_and_enforces_body_limit() {
        use polaris_plugin_sdk::llm::ReplayHistory;
        use tokio::{
            io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader},
            net::TcpListener,
        };
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let endpoint = format!("http://{}/v1", listener.local_addr().unwrap());
        let server = tokio::spawn(async move {
            for (expect_auth, body) in [
                (
                    false,
                    json!({"output":[{"type":"compaction","encrypted_content":"ok"}],"usage":{"input_tokens":5,"output_tokens":2}}).to_string(),
                ),
                (
                    true,
                    json!({"output":[{"type":"compaction","encrypted_content":"x".repeat(256)}]}).to_string(),
                ),
            ] {
                let (socket, _) = listener.accept().await.unwrap();
                let mut socket = BufReader::new(socket);
                let mut line = String::new();
                socket.read_line(&mut line).await.unwrap();
                let mut content_length = 0usize;
                let mut has_auth = false;
                loop {
                    line.clear();
                    assert_ne!(socket.read_line(&mut line).await.unwrap(), 0);
                    if line == "\r\n" {
                        break;
                    }
                    let lower = line.to_ascii_lowercase();
                    if lower.starts_with("authorization:") {
                        has_auth = true;
                    }
                    if let Some(len) = lower.strip_prefix("content-length:") {
                        content_length = len.trim().parse::<usize>().unwrap();
                    }
                }
                assert_eq!(has_auth, expect_auth);
                socket.read_exact(&mut vec![0; content_length]).await.unwrap();
                let resp = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
                let _ = socket.write_all(resp.as_bytes()).await;
            }
        });
        let http = reqwest::Client::builder()
            .no_proxy()
            .timeout(std::time::Duration::from_secs(5))
            .build()
            .unwrap();
        let make_req = || LlmRequest {
            tools: vec![],
            replay: Some(ReplayHistory {
                scope: format!("{endpoint}:scope"),
                parameters: json!({"model": "gpt-test"}),
                input: vec![json!({"type":"message","role":"user","content":"hi"})],
                sent_len: 1,
            }),
            model: "gpt-test".into(),
            system: None,
            messages: vec![],
            temperature: None,
            max_tokens: None,
            context_items: vec![],
            prompt_cache_key: None,
        };
        let ok = compact_with_limit(&http, &endpoint, "", "scope", make_req(), None, 4096)
            .await
            .unwrap();
        assert_eq!(ok.usage.total(), 7);
        let err = compact_with_limit(&http, &endpoint, "secret", "scope", make_req(), None, 64)
            .await;
        assert!(matches!(err, Err(LlmError::Parse(_))));
        server.await.unwrap();
    }
}
