//! Responses /compact retains the complete opaque output window for continuation.
use super::{transport_error, CompactResponse, LlmError, LlmRequest};
use serde_json::{json, Value};

pub async fn compact(
    http: &reqwest::Client,
    endpoint: &str,
    token: &str,
    scope: &str,
    request: LlmRequest,
    error_mapper: super::responses::ErrorMapper,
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
    let response = http
        .post(format!(
            "{}/responses/compact",
            endpoint.trim_end_matches('/')
        ))
        .bearer_auth(token)
        .json(&body)
        .send()
        .await
        .map_err(transport_error::reqwest)?;
    let status = response.status();
    let retry_after = transport_error::retry_after(response.headers());
    let raw = response.text().await;
    if !status.is_success() {
        let parsed = serde_json::from_str::<Value>(raw.as_deref().unwrap_or_default()).unwrap_or_default();
        if let Some(error) = error_mapper.and_then(|map| map(parsed.get("error").unwrap_or(&parsed))) {
            return Err(error);
        }
        if let Some(error) = transport_error::http(status.as_u16(), raw.as_deref().unwrap_or_default(), retry_after) {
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
    let raw = raw.map_err(transport_error::reqwest)?;
    let data: Value =
        serde_json::from_str(&raw).map_err(|_| LlmError::Parse("远程压缩接口返回格式错误".into()))?;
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
}
