//! Responses /compact retains the complete opaque output window for continuation.
use super::{CompactResponse, LlmError, LlmRequest, TokenUsage};
use serde_json::{json, Value};

pub(crate) async fn compact(
    http: &reqwest::Client,
    endpoint: &str,
    token: &str,
    request: LlmRequest,
) -> Result<CompactResponse, LlmError> {
    let mut input = request.context_items.clone();
    input.extend(request.messages.iter().map(|m| json!({"role":match m.role { super::Role::User=>"user", super::Role::Assistant=>"assistant" }, "content":m.content})));
    let mut body = json!({"model":request.model.0, "input":input});
    if let Some(system) = request.system {
        body["instructions"] = system.into();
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
        .map_err(|_| LlmError::Provider("远程压缩请求无法连接，请检查模型服务地址".into()))?;
    let status = response.status();
    let data: Value = response
        .json()
        .await
        .map_err(|_| LlmError::Parse("远程压缩接口返回格式错误".into()))?;
    if !status.is_success() {
        if super::context_length_error(&data["error"].to_string()) {
            return Err(LlmError::ContextLength);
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
        usage: TokenUsage {
            input_tokens: data["usage"]["input_tokens"]
                .as_u64()
                .unwrap_or(0)
                .min(u32::MAX as u64) as u32,
            output_tokens: data["usage"]["output_tokens"]
                .as_u64()
                .unwrap_or(0)
                .min(u32::MAX as u64) as u32,
        },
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
