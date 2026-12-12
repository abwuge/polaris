//! genai's native Ollama adapter ignores both reasoning_effort and extra_body.
//! Send the model's think setting through /api/chat and read its NDJSON stream.
use super::{LlmError, LlmRequest, LlmResponse, Role, ServiceTarget, TokenUsage, TransientKind};
use polaris_responses::transport_error;
use serde_json::{json, Value};

pub(super) async fn complete(
    http: &reqwest::Client,
    target: ServiceTarget,
    request: LlmRequest,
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
        outbound = outbound.bearer_auth(token);
    }
    let mut response = outbound.send().await.map_err(transport_error::reqwest)?;
    if !response.status().is_success() {
        let status = response.status().as_u16();
        let retry = transport_error::retry_after(response.headers());
        let body = response.text().await.unwrap_or_default();
        return Err(transport_error::http(status, &body, retry)
            .unwrap_or_else(|| LlmError::Provider(polaris_responses::http_error(status))));
    }

    let mut pending = Vec::new();
    let mut text = String::new();
    while let Some(chunk) = response.chunk().await.map_err(transport_error::reqwest)? {
        pending.extend_from_slice(&chunk);
        let mut stream = serde_json::Deserializer::from_slice(&pending).into_iter::<Value>();
        for frame in stream.by_ref() {
            let event = match frame {
                Ok(event) => event,
                Err(err) if err.is_eof() => break,
                Err(_) => return Err(LlmError::Parse("Ollama 响应格式错误".into())),
            };
            if let Some(error) = event.get("error") {
                return Err(transport_error::event(error).unwrap_or_else(|| {
                    LlmError::Provider("Ollama 生成失败，请检查模型设置".into())
                }));
            }
            if let Some(content) = event["message"]["content"].as_str() {
                text.push_str(content);
            }
            if event["done"] == true {
                if event["done_reason"]
                    .as_str()
                    .is_some_and(|reason| reason != "stop")
                    || text.trim().is_empty()
                {
                    return Err(LlmError::Parse("Ollama 未返回完整文本，请重试".into()));
                }
                let count = |key: &str| {
                    event[key]
                        .as_u64()
                        .and_then(|n| u32::try_from(n).ok())
                        .unwrap_or(0)
                };
                let usage = TokenUsage {
                    input_tokens: count("prompt_eval_count"),
                    output_tokens: count("eval_count"),
                    ..Default::default()
                };
                return Ok(LlmResponse {
                    text,
                    usage,
                    tool_calls: vec![],
                    replay: None,
                });
            }
        }
        pending.drain(..stream.byte_offset());
    }
    Err(LlmError::transient(TransientKind::InterruptedStream))
}
